//! Neutral fixed-width C-compatible ABI and wire contract for installable
//! Hex-native device packages (`#2990`).
//!
//! # Purpose
//! Define versioned, fixed-width `#[repr(C)]` ABI records, capability flags,
//! status codes, bounded wire frames, and validation contracts shared between
//! Hex control/host code and detached native device packages without exposing
//! Rust ABI layout, trait objects, allocator ownership, or unwinding across the
//! boundary.
//!
//! # Independent Versioning
//! Every package declares four independent version identifiers:
//! - `package_version` (`major.minor.patch`): distribution and update generation
//!   of the package artifact itself.
//! - `state_version` (`u32`): authored state payload format owned by the device
//!   for deterministic migration and project compatibility.
//! - `abi_version` (`u32`): binary call/wire contract version negotiated with
//!   the host ([`PACKAGE_ABI_VERSION_V1`]).
//! - `ui_version` (`u32`): declarative control/panel schema version consumed by
//!   the UI layer independently of DSP ABI or state format.
//!
//! # Thread Affinity, Allocation Ownership, and No-Unwind Rules
//! 1. **Control-thread operations** (`describe`, `parameter_descriptor`,
//!    `create`, `destroy`, `set_state`, `get_state`, `reset`) are serialized on
//!    a single control/preparation thread per instance. They may allocate only
//!    through the module's own allocator and must never return pointers that the
//!    host is expected to `free`.
//! 2. **Audio-thread operations** (`process`) run on a single realtime audio
//!    thread per active instance without concurrent control calls on that
//!    instance. `process` must perform **zero** heap allocations, **zero**
//!    frees, **zero** locks/syscalls, and **zero** blocking I/O. Every audio,
//!    parameter-event, and note-event buffer is host-owned, caller-borrowed for
//!    the duration of the call only, and bounded by [`PACKAGE_ABI_MAX_FRAMES`],
//!    [`PACKAGE_ABI_MAX_PARAM_EVENTS`], and [`PACKAGE_ABI_MAX_NOTE_EVENTS`].
//! 3. **No unwind crossing**: all exported C ABI entry points are `extern "C"`
//!    (never `C-unwind`). Any panic or C++ exception inside a module is a hard
//!    ABI violation; modules must catch/avoid unwinds and return a non-zero
//!    [`AbiStatus`] code instead.
//! 4. **Output validation**: the host validates every rendered stereo frame for
//!    finiteness after `process`; any NaN/Inf sample is rejected as
//!    [`AbiStatus::InvalidOutput`] and replaced with silence.
//!
//! # Execution Boundary Architecture Decision (`#2990`)
//! Two candidate execution boundaries were qualified on macOS arm64 against a
//! same-source static Rust baseline using detached C99 native modules
//! (`hex.pkg.utility` and `hex.pkg.sine`, compiled independently via Apple
//! `clang` with zero shared Rust ABI):
//!
//! - **Pre-run acceptance thresholds** (derived from Hex's existing host timing
//!   and callback budgets):
//!   - Declared added latency: **0 frames** (zero deliberate added wait/latency;
//!     never weakened to make IPC pass).
//!   - Audio callback allocations/frees: **0 total count, 0 total bytes, 0 net**.
//!   - Worst-case 96 kHz / 32-frame quantum (`333.3 µs`): 100-instance parallel
//!     batch and 8-device sequential chain must remain well below the quantum
//!     budget and within `<= 2.0x` of the same-source static baseline.
//!   - Failure handling: malformed ABI, NaN/Inf output, crashes, hangs, and
//!     teardown stalls must be detected and handled deterministically without
//!     corrupting host state.
//!
//! - **Selected two-tier boundary decision** (measured on `arm64-apple-darwin`
//!   release build, retained raw measurements in
//!   `research/observations/installed-devices-abi-qualification-2026-11-26.json`):
//!   1. **Active realtime audio execution (trusted/admitted factory & verified
//!      native packages)**: narrowly audited external C ABI loader crate
//!      (`third_party/hex-device-abi-*`, excluded from workspace membership so
//!      workspace `unsafe_code = "forbid"` stays intact, pinned `libc = "=0.2.190"`,
//!      `unsafe_op_in_unsafe_fn = "deny"`). Achieves **0 frames added latency**,
//!      **0 callback allocations/frees** (total and signed-net), and near-static
//!      throughput across 44.1/48/96 kHz and 32/64/128/512 frames: at 96 kHz /
//!      32 frames (`333.3 µs` quantum), 100 Utility instances took `4.05 µs` vs
//!      `3.36 µs` static (`1.20x`, `1.2%` of quantum), and an 8-device sequential
//!      chain (Sine + 7 Utilities) took `0.55 µs` vs `0.39 µs` static.
//!   2. **Untrusted discovery, validation, probing, and optional isolated
//!      execution**: contained-runner subprocess over fixed-width wire framing
//!      ([`AbiWireRequestHeader`] / [`AbiWireReplyHeader`]). Isolates crashes,
//!      hangs, and teardown stalls during package inspection/admission, while
//!      empirically demonstrating that per-block subprocess IPC cannot satisfy
//!      zero-latency 100-instance realtime budgets (`866.0 µs` = `260%` of the
//!      `333.3 µs` quantum at 96 kHz / 32 frames; `1,085.5 µs` = `150%` of the
//!      `725.6 µs` quantum at 44.1 kHz / 32 frames; `68.1 µs` for the 8-device
//!      chain = `124x` in-process C ABI).
//!
//! - **Unresolved platform limits explicitly recorded**:
//!   - Neither code-signature verification nor subprocess separation alone
//!     constitutes OS sandboxing (filesystem/network/entitlement confinement
//!     requires explicit OS sandbox policy and remains a separate trust gate).
//!   - An in-process native module that faults (`SIGSEGV`/`SIGABRT`) or hangs
//!     during active realtime processing can still fault or stall the host audio
//!     process; therefore arbitrary untrusted production loading is NOT enabled
//!     by this qualification contract and requires explicit trust/admission
//!     policy in follow-up milestones (`#2991`–`#3005`).

use crate::{DeviceContractError, DeviceTypeId, MAX_DEVICE_TYPE_ID_BYTES};

/// ASCII `"HEXD"` magic tag validating every C ABI descriptor and wire header.
pub const PACKAGE_ABI_MAGIC: u32 = 0x4845_5844;
/// Current negotiated C ABI version.
pub const PACKAGE_ABI_VERSION_V1: u32 = 1;
/// Hard per-block frame bound matching Hex's bounded audio processing blocks.
pub const PACKAGE_ABI_MAX_FRAMES: u32 = 512;
/// Default limit for parameters declared by a v1 native device package.
pub const PACKAGE_ABI_MAX_PARAMS: u32 = 64;
/// Explicitly negotiated effect or instrument capacity. Same-sample changes are indivisible.
pub const PACKAGE_ABI_WIDE_PARAMS: u32 = 640;
pub const CAP_WIDE_PARAMETERS: u64 = 1 << 15;
/// Clear instrument voices before events in the next process call. The host
/// resends current targets and never renders a synthetic frame for this reset.
pub const CAP_INSTRUMENT_RESET: u64 = 1 << 16;
/// Prepare the full typed instrument parameter bank on control. Setup-only
/// descriptors remain editable, but do not participate in runtime events.
/// With CAP_STATE_PERSISTENCE, restore nonempty opaque setup first, then
/// prepare the full bank and finally bind resources, on every fresh instance.
pub const CAP_INSTRUMENT_PREPARE: u64 = 1 << 17;
/// Prepare returns latency followed by the configured release bound, in
/// frames at this instance's rate. The descriptor still bounds every rate.
pub const CAP_PREPARED_TAIL: u64 = 1 << 18;
/// Instrument-only control call through the borrowed resource entry after
/// state and parameter preparation. No PCM pointer may outlive that call.
pub const CAP_RESOURCE_PREPARE: u64 = 1 << 19;
/// After resource preparation, an empty bank queries the final latency and
/// release bound without changing the configured instrument. The initial
/// nonempty bank reports provisional timing, still within descriptor bounds.
pub const CAP_RESOURCE_TAIL: u64 = 1 << 21;
/// One silent frame, no events or other flags. Do not advance DSP history.
pub const PROCESS_PREPARE_RESOURCES: u32 = 8;
/// Default limit for sample-offset parameter events per process call.
pub const PACKAGE_ABI_MAX_PARAM_EVENTS: u32 = 64;
/// Maximum sample-offset MIDI/note events per process call.
pub const PACKAGE_ABI_MAX_NOTE_EVENTS: u32 = 64;
/// Maximum borrowed immutable PCM resources per process call (`#3002`).
pub const PACKAGE_ABI_MAX_RESOURCES: u32 = crate::MAX_DEVICE_ASSET_REFERENCES as u32;
/// Maximum UTF-8 bytes in a parameter display label.
pub const PACKAGE_ABI_MAX_PARAM_NAME_BYTES: usize = 64;
/// Maximum opaque state bytes per package instance in v1.
pub const PACKAGE_ABI_MAX_STATE_BYTES: u32 = 4_096;
/// Maximum wire payload bytes for contained-runner IPC messages.
pub const PACKAGE_ABI_MAX_WIRE_PAYLOAD_BYTES: u32 = 65_536;

/// Explicit borrowed PCM channel layout across the C ABI (`#3002`).
pub const RESOURCE_LAYOUT_MONO: u32 = 1;
pub const RESOURCE_LAYOUT_STEREO_INTERLEAVED: u32 = 2;

/// Device category carried across the C ABI.
pub const DEVICE_KIND_AUDIO_EFFECT: u32 = 1;
pub const DEVICE_KIND_INSTRUMENT: u32 = 2;
pub const DEVICE_KIND_MIDI_PROCESSOR: u32 = 3;
pub const CAP_MIDI_PROCESSOR: u64 = 1 << 20;
/// MIDI modules exclusively use the transactional processor entry. Their
/// entire authored state is the ordered typed parameter table.
pub const MIDI_CAPABILITIES: u64 = CAP_MIDI_PROCESSOR
    | CAP_ZERO_LATENCY
    | CAP_PARAMETER_EVENTS
    | CAP_TYPED_PARAMETERS
    | CAP_NOTE_EVENTS;

/// Capability flags negotiated in [`AbiDescriptor::capabilities`].
pub const CAP_AUDIO_EFFECT: u64 = 1 << 0;
pub const CAP_INSTRUMENT: u64 = 1 << 1;
pub const CAP_PARAMETER_EVENTS: u64 = 1 << 2;
pub const CAP_NOTE_EVENTS: u64 = 1 << 3;
pub const CAP_ZERO_LATENCY: u64 = 1 << 4;
pub const CAP_STATE_PERSISTENCE: u64 = 1 << 5;
pub const CAP_NOTE_EXPRESSION: u64 = 1 << 6;
pub const CAP_CHANNEL_EXPRESSION: u64 = 1 << 7;
/// Module consumes host-borrowed immutable original-rate PCM views via the
/// optional `hex_device_abi_v1_resources_entry` vtable (`#3002`).
pub const CAP_BORROWED_RESOURCES: u64 = 1 << 8;
/// Effect accepts the extended process context with one borrowed stereo key.
pub const CAP_STEREO_SIDECHAIN: u64 = 1 << 9;

/// Opt in to typed parameter flags. Older modules' flags remain opaque.
pub const CAP_TYPED_PARAMETERS: u64 = 1 << 10;
/// An exact 0/1 toggle in the parameter table, presets and event stream.
pub const PARAM_BOOLEAN: u32 = 1;
/// Four positions in order: stereo, left, right, swap.
pub const PARAM_CHANNEL_MODE: u32 = 2;
/// Linear amplitude with a dB display.
pub const PARAM_AMPLITUDE: u32 = 4;
/// Frequency in Hz.
pub const PARAM_HZ: u32 = 8;
/// Disable when the single channel mode selects left or right.
pub const PARAM_STEREO_ONLY: u32 = 16;
/// Indexed choice. Query each label at CHOICE_QUERY | (index << 8) | choice.
pub const PARAM_CHOICE: u32 = 32;
pub const CHOICE_QUERY: u32 = 1 << 31;
pub const PARAM_LOG: u32 = 64;
/// Bits 8..15 encode a unit index. Zero has no explicit unit.
pub const PARAM_UNITS: &[&str] = &[
    "", "linear", "db", "hz", "ms", "%", "dbfs", "oct", "°", "deg", "s", "bit", "ct", "st",
    "turns", "x",
];
pub const PARAM_UNIT_MASK: u32 = 0xff00;
/// Effect has its own speculative transaction. Finish once after all chunks.
pub const CAP_FINISH_BLOCK: u64 = 1 << 12;
/// Borrow the exact performance beat and tempo at every effect input frame.
pub const CAP_EFFECT_CLOCK: u64 = 1 << 13;
/// Configure an effect on control and report latency at the actual rate.
pub const CAP_EFFECT_PREPARE: u64 = 1 << 14;
/// Optional transient audition. Selectors are independent of saved parameters.
/// Requires transactional history so a rollback preserves the accepted request.
pub const CAP_AUDITION: u64 = 1 << 23;
/// Instruments can use the channel field as a stable held-note slot (0..15)
/// for on, off, per-note pressure and pitch. CC74 uses 16 + slot for
/// per-note timbre, leaving MIDI channels 0..15 for ordinary channel CCs.
/// A slot can be reused immediately after off, even during a release tail.
pub const CAP_NOTE_SLOTS: u64 = 1 << 24;
pub const NOTE_SLOT_COUNT: u8 = 16;
/// Per-note bend and timbre without per-note pressure, for instruments
/// whose default preparation has no pressure route.
pub const CAP_NOTE_PITCH_TIMBRE: u64 = 1 << 25;
/// Prepare the exact 128 MIDI frequencies before state, parameters or PCM.
/// Note-on detune is then zero so the project tuning is applied exactly once.
pub const CAP_INSTRUMENT_TUNING: u64 = 1 << 26;
/// Read-only timing preflight and delivery before each instrument segment.
pub const CAP_INSTRUMENT_CLOCK: u64 = 1 << 27;
/// Optional instrument twins. The read-only compatibility predicate depends
/// only on immutable configuration. A successful check guarantees bounded,
/// infallible, allocation-free history transfer without consuming the source.
pub const CAP_INSTRUMENT_HISTORY: u64 = 1 << 28;
/// Receive active sample-rate modulation targets before rendering. Slots
/// are live (non-setup) parameters ordered by ascending parameter ID.
pub const CAP_INSTRUMENT_MODULATION: u64 = 1 << 29;
/// Optional control-time preparation of a per-occurrence pressure source.
pub const CAP_INSTRUMENT_PRESSURE: u64 = 1 << 30;
/// Full note identity lane. IDs pair with events in the next process call,
/// overriding the channel slot. A zero ID denotes a channel-wide event.
pub const CAP_VOICE_IDENTITIES: u64 = 1 << 31;
/// Per-occurrence gain and independent attenuation, copied before rendering.
/// The ramp coordinates are relative to the original unsplit host block.
pub const CAP_OCCURRENCE_GAINS: u64 = 1 << 32;
pub const MAX_OCCURRENCE_GAINS: usize = MAX_VOICE_IDENTITIES + PACKAGE_ABI_MAX_NOTE_EVENTS as usize;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct AbiOccurrenceGain {
    pub id: u64,
    pub start: f64,
    pub end: f64,
    pub span: u64,
    pub offset: u64,
    pub attenuation_start: f64,
    pub attenuation_end: f64,
    pub attenuation_span: u64,
    pub attenuation_offset: u64,
}

#[repr(C)]
pub struct AbiGainBatch {
    pub count: u32,
    /// One for parameter automation, zero for plain prepared playback.
    pub automated: u32,
    pub gains: [AbiOccurrenceGain; MAX_OCCURRENCE_GAINS],
}
impl Default for AbiGainBatch {
    fn default() -> Self {
        Self {
            count: 0,
            automated: 0,
            gains: [AbiOccurrenceGain::default(); MAX_OCCURRENCE_GAINS],
        }
    }
}

/// Append to the v1 identity and gain prefixes without changing either layout.
/// The host sends this extension after both prefixes, before every dense process.
pub const CAP_DENSE_NOTES: u64 = 1 << 33;
pub const DENSE_NOTE_LIMIT: usize = 259;
pub const EXTRA_NOTES: usize = DENSE_NOTE_LIMIT - PACKAGE_ABI_MAX_NOTE_EVENTS as usize;
#[repr(C)]
pub struct AbiDenseNotes {
    pub id_count: u32,
    pub gain_count: u32,
    pub ids: [u64; EXTRA_NOTES],
    pub gains: [AbiOccurrenceGain; EXTRA_NOTES],
}
impl Default for AbiDenseNotes {
    fn default() -> Self {
        Self {
            id_count: 0,
            gain_count: 0,
            ids: [0; EXTRA_NOTES],
            gains: [AbiOccurrenceGain::default(); EXTRA_NOTES],
        }
    }
}

pub type AbiNoteIdentities = [u64; PACKAGE_ABI_MAX_NOTE_EVENTS as usize];
pub const MAX_VOICE_IDENTITIES: usize = 64;

/// Immutable prepared capacity and release policy plus a strictly ascending
/// prefix of active IDs, including still-contributing released notes.
#[repr(C)]
pub struct AbiVoiceStatus {
    pub capacity: u32,
    pub steals_releasing: u32,
    pub count: u32,
    pub reserved: u32,
    pub ids: [u64; MAX_VOICE_IDENTITIES],
}

impl AbiVoiceStatus {
    pub const fn empty() -> Self {
        Self {
            capacity: 0,
            steals_releasing: 0,
            count: 0,
            reserved: 0,
            ids: [0; MAX_VOICE_IDENTITIES],
        }
    }

    pub fn active(&self) -> Result<&[u64], AbiStatus> {
        if !(1..=MAX_VOICE_IDENTITIES as u32).contains(&self.capacity)
            || self.count > self.capacity
            || self.steals_releasing > 1
            || self.reserved != 0
        {
            return Err(AbiStatus::InvalidArg);
        }
        let ids = &self.ids[..self.count as usize];
        if ids.first() == Some(&0) || ids.windows(2).any(|p| p[0] >= p[1]) {
            return Err(AbiStatus::InvalidArg);
        }
        Ok(ids)
    }
}

/// A zero parameter leaves the source active but unmapped. Other targets
/// must be live. The source is nonzero and the three values are in -1..=1.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AbiPressureRoute {
    pub source: u64,
    pub parameter: u32,
    pub amount: f32,
    pub range: [f32; 2],
}

/// Bit i%64 of word i/64 corresponds to live slot i, including wide banks.
pub type AbiInstrumentModulation = [u64; (PACKAGE_ABI_WIDE_PARAMS as usize).div_ceil(64)];

/// Q32.32 performance beats, including the end boundary. Missing beats use
/// u64::MAX. Transport 0 is unknown, 1 is stopped, 2 is running.
#[repr(C)]
pub struct AbiInstrumentClock {
    pub frames: u32,
    pub transport: u32,
    pub beats: [u64; PACKAGE_ABI_MAX_FRAMES as usize + 1],
}

/// Operations for the synchronous hex_device_abi_v1_audition export.
#[repr(u32)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AuditionOp {
    CanSelect = 0,
    Requested = 1,
    Select = 2,
    Release = 3,
    Cancel = 4,
    Reset = 5,
}

/// Export hex_device_abi_v1_take_dynamics_meter for committed readings.
pub const CAP_DYNAMICS_METER: u64 = 1 << 22;

/// Fixed-size output borrowed for one drain. Positive gain reduction is in
/// dB, detector peak is linear. Only 0 and 1 are valid clip indicators.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AbiDynamicsMeter {
    pub reduction_db: [f32; 2],
    pub post_input_peak: f32,
    pub clipped: u32,
}

impl AbiDynamicsMeter {
    pub fn is_valid(&self) -> bool {
        self.clipped <= 1
            && self.post_input_peak.is_finite()
            && self.post_input_peak >= 0.0
            && self.reduction_db.iter().all(|v| v.is_finite() && *v >= 0.0)
    }
}

/// Setup-only value. Effects support one choice, instruments support multiple typed controls.
pub const PARAM_SETUP: u32 = 1 << 16;
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct AbiClockFrame {
    pub beat_q32: u64,
    pub tempo_micro_bpm: u32,
    pub beat_available: u32,
}
/// Stateful effects must support bounded reset, rollback, snapshots, quiet
/// query and transfer between equal-rate instances of the same loaded module.
pub const CAP_PROCESS_HISTORY: u64 = 1 << 11;
pub const PROCESS_RESET: u32 = 1;
/// Restore the previous snapshot, then snapshot before the new transaction.
/// Flags apply once, before events; a commit needs no signal. The parameter
/// table remains live across rollback, the host resends changed values.
pub const PROCESS_RESTORE: u32 = 2;
pub const PROCESS_SNAPSHOT: u32 = 4;

/// Bitmask of all capability bits defined in ABI v1.
pub const CAP_KNOWN_MASK_V1: u64 = CAP_AUDIO_EFFECT
    | CAP_INSTRUMENT
    | CAP_PARAMETER_EVENTS
    | CAP_NOTE_EVENTS
    | CAP_ZERO_LATENCY
    | CAP_STATE_PERSISTENCE
    | CAP_NOTE_EXPRESSION
    | CAP_CHANNEL_EXPRESSION
    | CAP_BORROWED_RESOURCES
    | CAP_STEREO_SIDECHAIN
    | CAP_TYPED_PARAMETERS
    | CAP_PROCESS_HISTORY
    | CAP_FINISH_BLOCK
    | CAP_EFFECT_CLOCK
    | CAP_DYNAMICS_METER
    | CAP_AUDITION
    | CAP_NOTE_SLOTS
    | CAP_NOTE_PITCH_TIMBRE
    | CAP_INSTRUMENT_TUNING
    | CAP_INSTRUMENT_CLOCK
    | CAP_INSTRUMENT_HISTORY
    | CAP_INSTRUMENT_MODULATION
    | CAP_INSTRUMENT_PRESSURE
    | CAP_VOICE_IDENTITIES
    | CAP_OCCURRENCE_GAINS
    | CAP_DENSE_NOTES
    | CAP_EFFECT_PREPARE
    | CAP_WIDE_PARAMETERS
    | CAP_INSTRUMENT_RESET
    | CAP_INSTRUMENT_PREPARE
    | CAP_PREPARED_TAIL
    | CAP_RESOURCE_PREPARE
    | CAP_RESOURCE_TAIL
    | CAP_MIDI_PROCESSOR;

/// Note & expressive event kinds in [`AbiNoteEvent::kind`].
pub const NOTE_EVENT_ON: u32 = 1;
pub const NOTE_EVENT_OFF: u32 = 2;
pub const NOTE_EVENT_PITCH_BEND: u32 = 3;
pub const NOTE_EVENT_PRESSURE: u32 = 4;
pub const NOTE_EVENT_CC: u32 = 5;
pub const NOTE_EVENT_ALL_NOTES_OFF: u32 = 6;
/// Sentinel value in [`AbiNoteEvent::note`] indicating a channel-wide target
/// rather than a single MIDI note (valid for [`NOTE_EVENT_PITCH_BEND`],
/// [`NOTE_EVENT_PRESSURE`], and [`NOTE_EVENT_ALL_NOTES_OFF`]).
pub const NOTE_EVENT_CHANNEL_WIDE: u8 = 0xFF;
/// MIDI CC 74 (MPE / per-note timbre), which may carry either a MIDI channel
/// (`0..=15`) or target note pitch (`0..=127`) in [`AbiNoteEvent::channel`].
pub const NOTE_EVENT_CC_TIMBRE: u8 = 74;

/// Wire command opcodes for contained-runner IPC transport.
pub const WIRE_OP_DESCRIBE: u32 = 1;
pub const WIRE_OP_CREATE: u32 = 2;
pub const WIRE_OP_PROCESS: u32 = 3;
pub const WIRE_OP_SET_STATE: u32 = 4;
pub const WIRE_OP_GET_STATE: u32 = 5;
pub const WIRE_OP_DESTROY: u32 = 6;
pub const WIRE_OP_SHUTDOWN: u32 = 7;

/// Independent four-axis version tuple carried by every native device package.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ManifestVersions {
    pub package_major: u16,
    pub package_minor: u16,
    pub package_patch: u16,
    pub state_version: u32,
    pub abi_version: u32,
    pub ui_version: u32,
}

/// Fixed-width C ABI status codes returned across the boundary.
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbiStatus {
    Ok = 0,
    InvalidArg = 1,
    UnsupportedAbi = 2,
    SizeMismatch = 3,
    InvalidRate = 4,
    InvalidFrames = 5,
    InvalidState = 6,
    InvalidOutput = 7,
    AllocationFailed = 8,
    InternalFault = 9,
}

impl AbiStatus {
    pub const fn from_i32(raw: i32) -> Self {
        match raw {
            0 => Self::Ok,
            1 => Self::InvalidArg,
            2 => Self::UnsupportedAbi,
            3 => Self::SizeMismatch,
            4 => Self::InvalidRate,
            5 => Self::InvalidFrames,
            6 => Self::InvalidState,
            7 => Self::InvalidOutput,
            8 => Self::AllocationFailed,
            _ => Self::InternalFault,
        }
    }
}

/// Fixed-width C ABI device descriptor returned by `describe`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AbiDescriptor {
    pub struct_size: u32,
    pub magic: u32,
    pub abi_version: u32,
    pub device_kind: u32,
    pub state_version: u32,
    pub ui_version: u32,
    pub package_major: u16,
    pub package_minor: u16,
    pub package_patch: u16,
    pub reserved0: u16,
    pub capabilities: u64,
    pub reported_latency_frames: u32,
    pub tail_frames: u32,
    pub parameter_count: u32,
    pub max_state_bytes: u32,
    pub type_id_len: u32,
    pub reserved1: u32,
    pub type_id: [u8; MAX_DEVICE_TYPE_ID_BYTES],
}

impl AbiDescriptor {
    /// Validate magic, struct size, ABI version, independent version fields,
    /// capability negotiation bits, bounds, and canonical `DeviceTypeId`.
    pub fn validate(&self) -> Result<(DeviceTypeId, ManifestVersions), AbiStatus> {
        if self.magic != PACKAGE_ABI_MAGIC {
            return Err(AbiStatus::InvalidArg);
        }
        if self.struct_size as usize != std::mem::size_of::<Self>() {
            return Err(AbiStatus::SizeMismatch);
        }
        if self.abi_version != PACKAGE_ABI_VERSION_V1 {
            return Err(AbiStatus::UnsupportedAbi);
        }
        if self.reserved0 != 0 || self.reserved1 != 0 {
            return Err(AbiStatus::InvalidArg);
        }
        if self.state_version == 0 || self.ui_version == 0 {
            return Err(AbiStatus::InvalidArg);
        }
        if (self.capabilities & !CAP_KNOWN_MASK_V1) != 0 {
            return Err(AbiStatus::UnsupportedAbi);
        }
        if self.capabilities
            & (CAP_NOTE_PITCH_TIMBRE
                | CAP_INSTRUMENT_TUNING
                | CAP_INSTRUMENT_CLOCK
                | CAP_INSTRUMENT_HISTORY)
            != 0
            && (self.device_kind != DEVICE_KIND_INSTRUMENT
                || self.capabilities & CAP_NOTE_EVENTS == 0)
        {
            return Err(AbiStatus::InvalidArg);
        }
        if self.capabilities & CAP_DENSE_NOTES != 0 && self.capabilities & CAP_OCCURRENCE_GAINS == 0
        {
            return Err(AbiStatus::InvalidArg);
        }
        if self.capabilities & CAP_OCCURRENCE_GAINS != 0
            && self.capabilities & CAP_VOICE_IDENTITIES == 0
        {
            return Err(AbiStatus::InvalidArg);
        }
        let identity_required = CAP_NOTE_SLOTS | CAP_INSTRUMENT_RESET;
        if self.capabilities & CAP_VOICE_IDENTITIES != 0
            && self.capabilities & identity_required != identity_required
        {
            return Err(AbiStatus::InvalidArg);
        }
        let pressure_required =
            CAP_NOTE_EVENTS | CAP_NOTE_SLOTS | CAP_INSTRUMENT_PREPARE | CAP_PARAMETER_EVENTS;
        if self.capabilities & CAP_INSTRUMENT_PRESSURE != 0
            && (self.device_kind != DEVICE_KIND_INSTRUMENT
                || self.capabilities & pressure_required != pressure_required)
        {
            return Err(AbiStatus::InvalidArg);
        }
        if self.capabilities & CAP_INSTRUMENT_MODULATION != 0
            && (self.device_kind != DEVICE_KIND_INSTRUMENT
                || self.capabilities & CAP_PARAMETER_EVENTS == 0)
        {
            return Err(AbiStatus::InvalidArg);
        }
        // Reset must be able to clear every slot, including without borrowed PCM.
        if self.capabilities & CAP_NOTE_SLOTS != 0
            && (self.device_kind != DEVICE_KIND_INSTRUMENT
                || self.capabilities & CAP_NOTE_EVENTS == 0
                || self.capabilities & (CAP_CHANNEL_EXPRESSION | CAP_INSTRUMENT_RESET) == 0)
        {
            return Err(AbiStatus::InvalidArg);
        }
        if self.capabilities & CAP_RESOURCE_PREPARE != 0
            && (self.device_kind != DEVICE_KIND_INSTRUMENT
                || self.capabilities & CAP_BORROWED_RESOURCES == 0)
        {
            return Err(AbiStatus::InvalidArg);
        }
        if self.capabilities & CAP_RESOURCE_TAIL != 0
            && (self.capabilities & CAP_RESOURCE_PREPARE == 0
                || self.capabilities & CAP_PREPARED_TAIL == 0)
        {
            return Err(AbiStatus::InvalidArg);
        }
        if self.capabilities & CAP_PREPARED_TAIL != 0
            && self.capabilities & CAP_INSTRUMENT_PREPARE == 0
        {
            return Err(AbiStatus::InvalidArg);
        }
        if self.capabilities & CAP_INSTRUMENT_PREPARE != 0
            && (self.capabilities & CAP_TYPED_PARAMETERS == 0 || self.parameter_count == 0)
        {
            return Err(AbiStatus::InvalidArg);
        }
        if self.capabilities & (CAP_INSTRUMENT_RESET | CAP_INSTRUMENT_PREPARE) != 0
            && self.device_kind != DEVICE_KIND_INSTRUMENT
        {
            return Err(AbiStatus::InvalidArg);
        }
        if self.capabilities & CAP_EFFECT_PREPARE != 0
            && (self.device_kind != DEVICE_KIND_AUDIO_EFFECT
                || self.capabilities & (CAP_STATE_PERSISTENCE | CAP_ZERO_LATENCY) != 0
                || self.reported_latency_frames != 0)
        {
            return Err(AbiStatus::InvalidArg);
        }
        if self.capabilities & (CAP_DYNAMICS_METER | CAP_AUDITION) != 0
            && self.capabilities & CAP_FINISH_BLOCK == 0
        {
            return Err(AbiStatus::InvalidArg);
        }
        if self.capabilities & CAP_FINISH_BLOCK != 0 && self.capabilities & CAP_PROCESS_HISTORY == 0
        {
            return Err(AbiStatus::InvalidArg);
        }
        if self.capabilities
            & (CAP_STEREO_SIDECHAIN | CAP_PROCESS_HISTORY | CAP_EFFECT_CLOCK | CAP_EFFECT_PREPARE)
            != 0
            && self.device_kind != DEVICE_KIND_AUDIO_EFFECT
        {
            return Err(AbiStatus::InvalidArg);
        }
        if self.device_kind != DEVICE_KIND_MIDI_PROCESSOR
            && self.capabilities & CAP_MIDI_PROCESSOR != 0
        {
            return Err(AbiStatus::InvalidArg);
        }
        match self.device_kind {
            DEVICE_KIND_MIDI_PROCESSOR
                if self.capabilities == MIDI_CAPABILITIES
                    && self.tail_frames == 0
                    && self.max_state_bytes == 0 => {}
            DEVICE_KIND_AUDIO_EFFECT if (self.capabilities & CAP_AUDIO_EFFECT) != 0 => {}
            DEVICE_KIND_INSTRUMENT if (self.capabilities & CAP_INSTRUMENT) != 0 => {}
            _ => return Err(AbiStatus::InvalidArg),
        }
        if (self.capabilities & CAP_ZERO_LATENCY) != 0 && self.reported_latency_frames != 0 {
            return Err(AbiStatus::InvalidArg);
        }
        let limit = if self.capabilities & CAP_WIDE_PARAMETERS != 0 {
            if self.capabilities & CAP_PARAMETER_EVENTS == 0 {
                return Err(AbiStatus::InvalidArg);
            }
            PACKAGE_ABI_WIDE_PARAMS
        } else {
            PACKAGE_ABI_MAX_PARAMS
        };
        if self.parameter_count > limit || self.max_state_bytes > PACKAGE_ABI_MAX_STATE_BYTES {
            return Err(AbiStatus::InvalidArg);
        }
        let len = self.type_id_len as usize;
        if len == 0 || len > MAX_DEVICE_TYPE_ID_BYTES {
            return Err(AbiStatus::InvalidArg);
        }
        if self.type_id[len..].iter().any(|&b| b != 0) {
            return Err(AbiStatus::InvalidArg);
        }
        let text = std::str::from_utf8(&self.type_id[..len]).map_err(|_| AbiStatus::InvalidArg)?;
        let id = DeviceTypeId::new(text).map_err(|_: DeviceContractError| AbiStatus::InvalidArg)?;
        Ok((
            id,
            ManifestVersions {
                package_major: self.package_major,
                package_minor: self.package_minor,
                package_patch: self.package_patch,
                state_version: self.state_version,
                abi_version: self.abi_version,
                ui_version: self.ui_version,
            },
        ))
    }
}

/// Fixed-width C ABI parameter metadata record.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AbiParameterDescriptor {
    pub struct_size: u32,
    pub id: u32,
    pub min: f32,
    pub max: f32,
    pub default_value: f32,
    pub flags: u32,
    pub name_len: u32,
    pub reserved: u32,
    pub name: [u8; PACKAGE_ABI_MAX_PARAM_NAME_BYTES],
}

impl AbiParameterDescriptor {
    /// Interpret flags only when negotiated, preserving v1 float-only devices.
    pub fn parameter_flags(&self, capabilities: u64) -> Result<u32, AbiStatus> {
        if capabilities & CAP_TYPED_PARAMETERS == 0 {
            return Ok(0);
        }
        if self.flags & PARAM_SETUP != 0
            && capabilities & CAP_INSTRUMENT_PREPARE == 0
            && (capabilities & CAP_EFFECT_PREPARE == 0 || self.flags != PARAM_SETUP | PARAM_CHOICE)
        {
            return Err(AbiStatus::InvalidArg);
        }
        let unit = (self.flags & PARAM_UNIT_MASK) >> 8;
        let kind = self.flags & !(PARAM_STEREO_ONLY | PARAM_UNIT_MASK | PARAM_SETUP);
        if unit as usize >= PARAM_UNITS.len()
            || (unit != 0 && !matches!(kind, 0 | PARAM_LOG | PARAM_AMPLITUDE))
        {
            return Err(AbiStatus::InvalidArg);
        }
        let valid = match kind {
            PARAM_CHOICE => {
                self.min == 0.
                    && self.max.fract() == 0.
                    && ((1.0..=63.).contains(&self.max)
                        || (self.max == 0.
                            && self.flags & PARAM_SETUP != 0
                            && capabilities & CAP_INSTRUMENT_PREPARE != 0))
                    && self.default_value.fract() == 0.
            }
            PARAM_LOG => self.min > 0.,
            0 => true,
            PARAM_BOOLEAN => {
                self.min == 0. && self.max == 1. && matches!(self.default_value, 0. | 1.)
            }
            PARAM_CHANNEL_MODE => {
                self.flags == PARAM_CHANNEL_MODE
                    && self.min == 0.
                    && self.max == 3.
                    && self.default_value.fract() == 0.
            }
            PARAM_AMPLITUDE | PARAM_HZ => self.min >= 0.,
            _ => false,
        };
        valid.then_some(self.flags).ok_or(AbiStatus::InvalidArg)
    }

    pub fn validate(&self) -> Result<&str, AbiStatus> {
        if self.struct_size as usize != std::mem::size_of::<Self>() {
            return Err(AbiStatus::SizeMismatch);
        }
        if self.id == 0 || self.reserved != 0 {
            return Err(AbiStatus::InvalidArg);
        }
        if !self.min.is_finite()
            || !self.max.is_finite()
            || !self.default_value.is_finite()
            || self.min > self.max
            || self.default_value < self.min
            || self.default_value > self.max
        {
            return Err(AbiStatus::InvalidArg);
        }
        let len = self.name_len as usize;
        if len == 0 || len > PACKAGE_ABI_MAX_PARAM_NAME_BYTES {
            return Err(AbiStatus::InvalidArg);
        }
        if self.name[len..].iter().any(|&b| b != 0) {
            return Err(AbiStatus::InvalidArg);
        }
        std::str::from_utf8(&self.name[..len]).map_err(|_| AbiStatus::InvalidArg)
    }
}

/// Sample-offset parameter event delivered to `process`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AbiParamEvent {
    pub sample_offset: u32,
    pub parameter_id: u32,
    pub value: f32,
    pub reserved: u32,
}

/// Bounded processor dispatch. See the SDK header for the per-operation
/// fields. Control prepares the complete typed parameter table once.
pub const MIDI_MAX_EVENTS: usize = 259;
pub const MIDI_PREPARE: u32 = 1;
pub const MIDI_PREFLIGHT: u32 = 2;
pub const MIDI_PROCESS: u32 = 3;
pub const MIDI_PREFLIGHT_FLUSH: u32 = 4;
pub const MIDI_FLUSH: u32 = 5;
pub const MIDI_STATUS: u32 = 6;
pub const MIDI_RESET: u32 = 7;
pub const MIDI_CAN_COPY: u32 = 8;
pub const MIDI_COPY: u32 = 9;
pub const MIDI_NARROW: u32 = 10;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AbiMidiRequest {
    pub op: u32,
    pub frames: u32,
    pub input_count: u32,
    pub output_capacity: u32,
    pub offset: u32,
    pub parameter_count: u32,
    pub parameters: [f32; PACKAGE_ABI_MAX_PARAMS as usize],
}

impl AbiMidiRequest {
    pub const fn new(op: u32) -> Self {
        Self {
            op,
            frames: 0,
            input_count: 0,
            output_capacity: 0,
            offset: 0,
            parameter_count: 0,
            parameters: [0.; PACKAGE_ABI_MAX_PARAMS as usize],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AbiMidiReply {
    pub runtime_version: u32,
    pub twin_bytes: u32,
    pub max_input: u32,
    pub max_output: u32,
    pub max_active: u32,
    pub max_work: u32,
    pub count: u32,
    pub work: u32,
    pub active: u32,
    pub quiet: u32,
    pub pending: u32,
    pub compatible: u32,
}

/// MIDI processor events retain exact occurrence identity. Onsets use key
/// and velocity, CC uses controller number and value. Per-note bend is in
/// cents. Channel bend and expression bend are signed 14-bit values.
/// Unused fields must be zero. Frame offsets are relative to the input block.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AbiMidiEvent {
    pub occurrence_id: u64,
    pub frame_offset: u32,
    pub kind: u32,
    pub key: u32,
    pub value: i32,
}

pub const MIDI_ON: u32 = 1;
pub const MIDI_OFF: u32 = 2;
pub const MIDI_PRESSURE: u32 = 3;
pub const MIDI_TIMBRE: u32 = 4;
pub const MIDI_NOTE_BEND: u32 = 5;
pub const MIDI_CC: u32 = 6;
pub const MIDI_BEND: u32 = 7;
pub const MIDI_CHANNEL_PRESSURE: u32 = 8;
pub const MIDI_WHEEL: u32 = 9;
pub const MIDI_EXPRESSION_BEND: u32 = 10;

/// Sample-offset note event delivered to instrument `process`.
///
/// Per-`kind` field invariants enforced by [`AbiNoteEvent::validate`]:
/// - [`NOTE_EVENT_ON`] / [`NOTE_EVENT_OFF`]: `note <= 127`, `channel <= 15`.
/// - [`NOTE_EVENT_PITCH_BEND`] / [`NOTE_EVENT_PRESSURE`] /
///   [`NOTE_EVENT_ALL_NOTES_OFF`]: `note <= 127 || note == NOTE_EVENT_CHANNEL_WIDE`,
///   `channel <= 15`.
/// - [`NOTE_EVENT_CC`]: `note <= 127` (MIDI CC number); when
///   `note == NOTE_EVENT_CC_TIMBRE` (CC74), `channel <= 127` (carries target
///   MIDI note pitch `0..=127` for legacy per-note timbre, a slot encoded
///   according to [`CAP_NOTE_SLOTS`], or MIDI channel `0..=15`);
///   for all other CCs, `channel <= 15`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AbiNoteEvent {
    pub sample_offset: u32,
    pub kind: u32,
    pub note: u8,
    pub channel: u8,
    pub reserved0: u16,
    pub velocity: f32,
    pub detune_cents: f32,
    pub reserved1: u32,
}

impl AbiNoteEvent {
    /// Validate one C ABI v1 note or expressive event against a block of `frames`.
    pub fn validate(&self, frames: u32) -> Result<(), AbiStatus> {
        if self.sample_offset >= frames
            || self.reserved0 != 0
            || self.reserved1 != 0
            || !self.velocity.is_finite()
            || !self.detune_cents.is_finite()
        {
            return Err(AbiStatus::InvalidArg);
        }
        let valid_target = match self.kind {
            NOTE_EVENT_ON | NOTE_EVENT_OFF => self.note <= 127 && self.channel <= 15,
            NOTE_EVENT_PITCH_BEND | NOTE_EVENT_PRESSURE | NOTE_EVENT_ALL_NOTES_OFF => {
                (self.note <= 127 || self.note == NOTE_EVENT_CHANNEL_WIDE) && self.channel <= 15
            }
            NOTE_EVENT_CC => {
                self.note <= 127
                    && if self.note == NOTE_EVENT_CC_TIMBRE {
                        self.channel <= 127
                    } else {
                        self.channel <= 15
                    }
            }
            _ => false,
        };
        if !valid_target {
            return Err(AbiStatus::InvalidArg);
        }
        Ok(())
    }
}

/// Per-block C ABI process context header.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AbiProcessContext {
    pub struct_size: u32,
    pub abi_version: u32,
    pub sample_rate: u32,
    pub frames: u32,
    pub param_event_count: u32,
    pub note_event_count: u32,
    pub flags: u32,
    pub reserved: u32,
}

impl AbiProcessContext {
    pub const fn new(
        sample_rate: u32,
        frames: u32,
        param_event_count: u32,
        note_event_count: u32,
    ) -> Self {
        Self {
            struct_size: std::mem::size_of::<Self>() as u32,
            abi_version: PACKAGE_ABI_VERSION_V1,
            sample_rate,
            frames,
            param_event_count,
            note_event_count,
            flags: 0,
            reserved: 0,
        }
    }

    pub fn validate(&self) -> Result<(), AbiStatus> {
        self.validate_for_capabilities(0)
    }

    pub fn validate_for_capabilities(&self, capabilities: u64) -> Result<(), AbiStatus> {
        let event_limit = if capabilities & CAP_WIDE_PARAMETERS != 0 {
            PACKAGE_ABI_WIDE_PARAMS
        } else {
            PACKAGE_ABI_MAX_PARAM_EVENTS
        };
        if self.struct_size as usize != std::mem::size_of::<Self>() {
            return Err(AbiStatus::SizeMismatch);
        }
        if self.abi_version != PACKAGE_ABI_VERSION_V1 {
            return Err(AbiStatus::UnsupportedAbi);
        }
        if !crate::is_supported_package_abi_sample_rate(self.sample_rate) {
            return Err(AbiStatus::InvalidRate);
        }
        if self.frames == 0 || self.frames > PACKAGE_ABI_MAX_FRAMES {
            return Err(AbiStatus::InvalidFrames);
        }
        if self.flags == PROCESS_PREPARE_RESOURCES {
            return if capabilities & CAP_RESOURCE_PREPARE != 0
                && capabilities & CAP_BORROWED_RESOURCES != 0
                && self.frames == 1
                && self.note_event_count == 0
                && self.param_event_count == 0
                && self.reserved == 0
            {
                Ok(())
            } else {
                Err(AbiStatus::InvalidArg)
            };
        }
        let note_limit = if capabilities & CAP_DENSE_NOTES != 0 {
            DENSE_NOTE_LIMIT as u32
        } else {
            PACKAGE_ABI_MAX_NOTE_EVENTS
        };
        if self.param_event_count > event_limit
            || self.note_event_count > note_limit
            || self.flags & !(PROCESS_RESET | PROCESS_RESTORE | PROCESS_SNAPSHOT) != 0
            || self.reserved != 0
        {
            return Err(AbiStatus::InvalidArg);
        }
        Ok(())
    }
}

/// Fixed-width metadata accompanying one host-borrowed immutable original-rate
/// PCM view across the C ABI (`#3002`). Carries explicit slot, asset ID,
/// original sample rate, channel layout, frame extent, and verified content /
/// derivation digests — never filesystem paths, host pointers, or ownership.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AbiResourceDescriptor {
    pub struct_size: u32,
    pub slot: u32,
    pub asset_id: u64,
    pub sample_rate: u32,
    pub channel_layout: u32,
    pub frame_count: u64,
    pub derivation_version: u32,
    pub reserved: u32,
    pub content_sha256: [u8; 32],
    pub derivation_sha256: [u8; 32],
}

impl AbiResourceDescriptor {
    pub const fn empty() -> Self {
        Self {
            struct_size: std::mem::size_of::<Self>() as u32,
            slot: 0,
            asset_id: 0,
            sample_rate: 0,
            channel_layout: 0,
            frame_count: 0,
            derivation_version: 0,
            reserved: 0,
            content_sha256: [0u8; 32],
            derivation_sha256: [0u8; 32],
        }
    }

    pub fn validate(&self) -> Result<(), AbiStatus> {
        if self.struct_size as usize != std::mem::size_of::<Self>() {
            return Err(AbiStatus::SizeMismatch);
        }
        if self.slot == 0
            || self.asset_id == 0
            || self.frame_count == 0
            || self.derivation_version == 0
            || self.reserved != 0
        {
            return Err(AbiStatus::InvalidArg);
        }
        if !crate::is_supported_package_abi_sample_rate(self.sample_rate) {
            return Err(AbiStatus::InvalidRate);
        }
        if self.channel_layout != RESOURCE_LAYOUT_MONO
            && self.channel_layout != RESOURCE_LAYOUT_STEREO_INTERLEAVED
        {
            return Err(AbiStatus::InvalidArg);
        }
        Ok(())
    }
}

/// Fixed-width little-endian wire request header for contained-runner IPC.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AbiWireRequestHeader {
    pub magic: u32,
    pub abi_version: u32,
    pub opcode: u32,
    pub instance_id: u32,
    pub payload_bytes: u32,
    pub reserved: u32,
}

impl AbiWireRequestHeader {
    pub const BYTE_LEN: usize = 24;

    pub fn encode(self) -> [u8; Self::BYTE_LEN] {
        let mut out = [0u8; Self::BYTE_LEN];
        out[0..4].copy_from_slice(&self.magic.to_le_bytes());
        out[4..8].copy_from_slice(&self.abi_version.to_le_bytes());
        out[8..12].copy_from_slice(&self.opcode.to_le_bytes());
        out[12..16].copy_from_slice(&self.instance_id.to_le_bytes());
        out[16..20].copy_from_slice(&self.payload_bytes.to_le_bytes());
        out[20..24].copy_from_slice(&self.reserved.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8; Self::BYTE_LEN]) -> Result<Self, AbiStatus> {
        let header = Self {
            magic: u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            abi_version: u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            opcode: u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            instance_id: u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
            payload_bytes: u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]),
            reserved: u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]),
        };
        if header.magic != PACKAGE_ABI_MAGIC {
            return Err(AbiStatus::InvalidArg);
        }
        if header.abi_version != PACKAGE_ABI_VERSION_V1 {
            return Err(AbiStatus::UnsupportedAbi);
        }
        if header.reserved != 0 || header.payload_bytes > PACKAGE_ABI_MAX_WIRE_PAYLOAD_BYTES {
            return Err(AbiStatus::InvalidArg);
        }
        Ok(header)
    }
}

/// Fixed-width little-endian wire reply header for contained-runner IPC.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AbiWireReplyHeader {
    pub magic: u32,
    pub abi_version: u32,
    pub status: i32,
    pub instance_id: u32,
    pub payload_bytes: u32,
    pub reserved: u32,
}

impl AbiWireReplyHeader {
    pub const BYTE_LEN: usize = 24;

    pub fn encode(self) -> [u8; Self::BYTE_LEN] {
        let mut out = [0u8; Self::BYTE_LEN];
        out[0..4].copy_from_slice(&self.magic.to_le_bytes());
        out[4..8].copy_from_slice(&self.abi_version.to_le_bytes());
        out[8..12].copy_from_slice(&self.status.to_le_bytes());
        out[12..16].copy_from_slice(&self.instance_id.to_le_bytes());
        out[16..20].copy_from_slice(&self.payload_bytes.to_le_bytes());
        out[20..24].copy_from_slice(&self.reserved.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8; Self::BYTE_LEN]) -> Result<Self, AbiStatus> {
        let header = Self {
            magic: u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            abi_version: u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            status: i32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            instance_id: u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
            payload_bytes: u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]),
            reserved: u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]),
        };
        if header.magic != PACKAGE_ABI_MAGIC {
            return Err(AbiStatus::InvalidArg);
        }
        if header.abi_version != PACKAGE_ABI_VERSION_V1 {
            return Err(AbiStatus::UnsupportedAbi);
        }
        if header.reserved != 0 || header.payload_bytes > PACKAGE_ABI_MAX_WIRE_PAYLOAD_BYTES {
            return Err(AbiStatus::InvalidArg);
        }
        Ok(header)
    }
}

/// Validate that every stereo sample produced by a native package is finite.
/// On failure the caller must silence output rather than propagating NaN/Inf.
#[inline]
pub fn validate_pcm_output(frames: &[[f32; 2]]) -> Result<(), AbiStatus> {
    for &[l, r] in frames {
        if !l.is_finite() || !r.is_finite() {
            return Err(AbiStatus::InvalidOutput);
        }
    }
    Ok(())
}

/// Magic 4-byte prefix for canonical package-state envelopes stored inside
/// `NativeDeviceState::payload()`.
pub const PACKAGE_STATE_ENVELOPE_MAGIC: [u8; 4] = *b"HXPS";
/// Envelope format version.
pub const PACKAGE_STATE_ENVELOPE_VERSION: u8 = 1;

/// Exact immutable package identity pinned alongside opaque device state
/// bytes in project/preset/history payloads (`#2992`, `#2993`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageIdentityEnvelope {
    pub publisher_id: String,
    pub type_id: String,
    pub package_major: u16,
    pub package_minor: u16,
    pub package_patch: u16,
    pub state_version: u32,
    pub abi_version: u32,
    pub ui_version: u32,
    pub package_sha256: [u8; 32],
}

impl PackageIdentityEnvelope {
    /// Encode this package identity together with raw device-owned state bytes
    /// into a bounded deterministic payload suitable for `NativeDeviceState`.
    pub fn encode_with_raw_state(&self, raw_state: &[u8]) -> Result<Vec<u8>, DeviceContractError> {
        if self.publisher_id.is_empty()
            || self.publisher_id.len() > 64
            || self.type_id.is_empty()
            || self.type_id.len() > MAX_DEVICE_TYPE_ID_BYTES
        {
            return Err(DeviceContractError::MalformedState);
        }
        DeviceTypeId::new(&self.type_id)?;
        if raw_state.len() > PACKAGE_ABI_MAX_STATE_BYTES as usize {
            return Err(DeviceContractError::StateTooLarge);
        }
        let total = 4
            + 1
            + 2
            + 2
            + 2
            + 4
            + 4
            + 4
            + 32
            + 1
            + self.publisher_id.len()
            + 1
            + self.type_id.len()
            + 4
            + raw_state.len();
        if total > crate::MAX_NATIVE_DEVICE_STATE_BYTES {
            return Err(DeviceContractError::StateTooLarge);
        }
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&PACKAGE_STATE_ENVELOPE_MAGIC);
        out.push(PACKAGE_STATE_ENVELOPE_VERSION);
        out.extend_from_slice(&self.package_major.to_le_bytes());
        out.extend_from_slice(&self.package_minor.to_le_bytes());
        out.extend_from_slice(&self.package_patch.to_le_bytes());
        out.extend_from_slice(&self.state_version.to_le_bytes());
        out.extend_from_slice(&self.abi_version.to_le_bytes());
        out.extend_from_slice(&self.ui_version.to_le_bytes());
        out.extend_from_slice(&self.package_sha256);
        out.push(self.publisher_id.len() as u8);
        out.extend_from_slice(self.publisher_id.as_bytes());
        out.push(self.type_id.len() as u8);
        out.extend_from_slice(self.type_id.as_bytes());
        out.extend_from_slice(&(raw_state.len() as u32).to_le_bytes());
        out.extend_from_slice(raw_state);
        Ok(out)
    }

    /// Decode a canonical package state envelope, returning the pinned package
    /// identity and borrowed raw device state slice without executing module code.
    pub fn decode_with_raw_state(bytes: &[u8]) -> Result<(Self, &[u8]), DeviceContractError> {
        if bytes.len() < 4 + 1 + 6 + 12 + 32 + 2 + 4 {
            return Err(DeviceContractError::MalformedState);
        }
        if bytes[0..4] != PACKAGE_STATE_ENVELOPE_MAGIC {
            return Err(DeviceContractError::MalformedState);
        }
        if bytes[4] != PACKAGE_STATE_ENVELOPE_VERSION {
            return Err(DeviceContractError::UnsupportedStateVersion);
        }
        let package_major = u16::from_le_bytes([bytes[5], bytes[6]]);
        let package_minor = u16::from_le_bytes([bytes[7], bytes[8]]);
        let package_patch = u16::from_le_bytes([bytes[9], bytes[10]]);
        let state_version = u32::from_le_bytes([bytes[11], bytes[12], bytes[13], bytes[14]]);
        let abi_version = u32::from_le_bytes([bytes[15], bytes[16], bytes[17], bytes[18]]);
        let ui_version = u32::from_le_bytes([bytes[19], bytes[20], bytes[21], bytes[22]]);
        let mut package_sha256 = [0u8; 32];
        package_sha256.copy_from_slice(&bytes[23..55]);
        let mut cursor = 55usize;

        let pub_len = usize::from(
            *bytes
                .get(cursor)
                .ok_or(DeviceContractError::MalformedState)?,
        );
        cursor += 1;
        if pub_len == 0 || pub_len > 64 || cursor + pub_len > bytes.len() {
            return Err(DeviceContractError::MalformedState);
        }
        let publisher_id = std::str::from_utf8(&bytes[cursor..cursor + pub_len])
            .map_err(|_| DeviceContractError::MalformedState)?
            .to_owned();
        cursor += pub_len;

        let type_len = usize::from(
            *bytes
                .get(cursor)
                .ok_or(DeviceContractError::MalformedState)?,
        );
        cursor += 1;
        if type_len == 0 || type_len > MAX_DEVICE_TYPE_ID_BYTES || cursor + type_len > bytes.len() {
            return Err(DeviceContractError::MalformedState);
        }
        let type_id = std::str::from_utf8(&bytes[cursor..cursor + type_len])
            .map_err(|_| DeviceContractError::MalformedState)?
            .to_owned();
        DeviceTypeId::new(&type_id)?;
        cursor += type_len;

        if cursor + 4 > bytes.len() {
            return Err(DeviceContractError::MalformedState);
        }
        let raw_len = u32::from_le_bytes([
            bytes[cursor],
            bytes[cursor + 1],
            bytes[cursor + 2],
            bytes[cursor + 3],
        ]) as usize;
        cursor += 4;
        if cursor + raw_len != bytes.len() {
            return Err(DeviceContractError::MalformedState);
        }
        Ok((
            Self {
                publisher_id,
                type_id,
                package_major,
                package_minor,
                package_patch,
                state_version,
                abi_version,
                ui_version,
                package_sha256,
            },
            &bytes[cursor..],
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_descriptor() -> AbiDescriptor {
        let mut type_id = [0u8; MAX_DEVICE_TYPE_ID_BYTES];
        let name = b"hex.pkg.utility";
        type_id[..name.len()].copy_from_slice(name);
        AbiDescriptor {
            struct_size: std::mem::size_of::<AbiDescriptor>() as u32,
            magic: PACKAGE_ABI_MAGIC,
            abi_version: PACKAGE_ABI_VERSION_V1,
            device_kind: DEVICE_KIND_AUDIO_EFFECT,
            state_version: 2,
            ui_version: 3,
            package_major: 1,
            package_minor: 4,
            package_patch: 7,
            reserved0: 0,
            capabilities: CAP_AUDIO_EFFECT | CAP_PARAMETER_EVENTS | CAP_ZERO_LATENCY,
            reported_latency_frames: 0,
            tail_frames: 0,
            parameter_count: 5,
            max_state_bytes: 256,
            type_id_len: name.len() as u32,
            reserved1: 0,
            type_id,
        }
    }

    #[test]
    fn voice_identity_readback_checks_order_and_capacity() {
        let mut status = AbiVoiceStatus::empty();
        assert!(status.active().is_err());
        status.capacity = 2;
        status.count = 2;
        for pair in [[0, 1], [1, 1], [3, 1]] {
            status.ids[..2].copy_from_slice(&pair);
            assert!(status.active().is_err());
        }
        status.ids[..2].copy_from_slice(&[1, u64::MAX]);
        assert_eq!(status.active().unwrap(), &[1, u64::MAX]);
        status.count = 3;
        assert!(status.active().is_err());
        status.capacity = u32::MAX;
        assert!(status.active().is_err());
    }

    #[test]
    fn dense_note_limit_is_opt_in_and_bounded() {
        let mut ctx = AbiProcessContext::new(48000, 512, 0, 259);
        assert!(ctx.validate().is_err());
        assert!(ctx.validate_for_capabilities(CAP_DENSE_NOTES).is_ok());
        ctx.note_event_count += 1;
        assert!(ctx.validate_for_capabilities(CAP_DENSE_NOTES).is_err());
        assert_eq!(std::mem::size_of::<AbiDenseNotes>(), 15608);
    }
    #[test]
    fn gains_require_full_note_identity() {
        assert_eq!(std::mem::size_of::<AbiOccurrenceGain>(), 72);
        assert_eq!(std::mem::size_of::<AbiGainBatch>(), 9224);
        let mut d = valid_descriptor();
        d.device_kind = DEVICE_KIND_INSTRUMENT;
        d.capabilities = CAP_INSTRUMENT
            | CAP_NOTE_EVENTS
            | CAP_NOTE_SLOTS
            | CAP_INSTRUMENT_RESET
            | CAP_OCCURRENCE_GAINS;
        assert!(d.validate().is_err());
        d.capabilities |= CAP_VOICE_IDENTITIES;
        assert!(d.validate().is_ok());
    }
    #[test]
    fn voice_identities_require_slots_and_reset() {
        let mut d = valid_descriptor();
        d.device_kind = DEVICE_KIND_INSTRUMENT;
        d.capabilities =
            CAP_INSTRUMENT | CAP_NOTE_EVENTS | CAP_VOICE_IDENTITIES | CAP_INSTRUMENT_RESET;
        assert!(d.validate().is_err());
        d.capabilities |= CAP_NOTE_SLOTS;
        assert!(d.validate().is_ok());
        d.capabilities &= !CAP_INSTRUMENT_RESET;
        assert!(d.validate().is_err());
    }

    #[test]
    fn prepared_pressure_requires_slot_addressed_instrument_preparation() {
        assert_eq!(std::mem::size_of::<AbiPressureRoute>(), 24);
        let mut d = valid_descriptor();
        d.device_kind = DEVICE_KIND_INSTRUMENT;
        d.parameter_count = 1;
        d.capabilities = CAP_INSTRUMENT
            | CAP_TYPED_PARAMETERS
            | CAP_INSTRUMENT_PRESSURE
            | CAP_NOTE_EVENTS
            | CAP_PARAMETER_EVENTS
            | CAP_INSTRUMENT_RESET
            | CAP_INSTRUMENT_PREPARE;
        assert!(d.validate().is_err());
        d.capabilities |= CAP_NOTE_SLOTS;
        assert!(d.validate().is_ok());
    }

    #[test]
    fn instrument_modulation_requires_parameter_events() {
        let mut d = valid_descriptor();
        d.capabilities |= CAP_INSTRUMENT_MODULATION | CAP_PARAMETER_EVENTS;
        assert!(d.validate().is_err());
        d.device_kind = DEVICE_KIND_INSTRUMENT;
        d.capabilities = CAP_INSTRUMENT | CAP_INSTRUMENT_MODULATION | CAP_NOTE_EVENTS;
        assert!(d.validate().is_err());
        d.capabilities |= CAP_PARAMETER_EVENTS;
        assert!(d.validate().is_ok());
    }

    #[test]
    fn instrument_history_requires_a_note_instrument() {
        let mut d = valid_descriptor();
        d.capabilities |= CAP_INSTRUMENT_HISTORY | CAP_NOTE_EVENTS;
        assert!(d.validate().is_err());
        d.device_kind = DEVICE_KIND_INSTRUMENT;
        d.capabilities = CAP_INSTRUMENT | CAP_INSTRUMENT_HISTORY;
        assert!(d.validate().is_err());
        d.capabilities |= CAP_NOTE_EVENTS;
        assert!(d.validate().is_ok());
    }

    #[test]
    fn instrument_clock_has_one_extra_beat_and_requires_a_note_instrument() {
        assert_eq!(std::mem::size_of::<AbiInstrumentClock>(), 4112);
        let mut d = valid_descriptor();
        d.capabilities |= CAP_INSTRUMENT_CLOCK | CAP_NOTE_EVENTS;
        assert!(d.validate().is_err());
        d.device_kind = DEVICE_KIND_INSTRUMENT;
        d.capabilities = CAP_INSTRUMENT | CAP_INSTRUMENT_CLOCK;
        assert!(d.validate().is_err());
        d.capabilities |= CAP_NOTE_EVENTS;
        assert!(d.validate().is_ok());
    }

    #[test]
    fn tuning_requires_a_note_instrument() {
        let mut d = valid_descriptor();
        d.capabilities |= CAP_INSTRUMENT_TUNING | CAP_NOTE_EVENTS;
        assert!(d.validate().is_err());
        d.device_kind = DEVICE_KIND_INSTRUMENT;
        d.capabilities = CAP_INSTRUMENT | CAP_INSTRUMENT_TUNING;
        assert!(d.validate().is_err());
        d.capabilities |= CAP_NOTE_EVENTS;
        assert!(d.validate().is_ok());
    }

    #[test]
    fn note_slots_require_an_instrument_with_note_events_and_reset() {
        let mut d = valid_descriptor();
        d.capabilities |= CAP_NOTE_PITCH_TIMBRE | CAP_NOTE_EVENTS;
        assert!(d.validate().is_err());
        d.capabilities =
            CAP_AUDIO_EFFECT | CAP_NOTE_SLOTS | CAP_NOTE_EVENTS | CAP_CHANNEL_EXPRESSION;
        assert!(d.validate().is_err());
        d.device_kind = DEVICE_KIND_INSTRUMENT;
        d.capabilities = CAP_INSTRUMENT | CAP_NOTE_SLOTS | CAP_NOTE_EVENTS;
        assert!(d.validate().is_err());
        d.capabilities |= CAP_CHANNEL_EXPRESSION;
        assert!(d.validate().is_ok());
        d.capabilities &= !CAP_NOTE_EVENTS;
        assert!(d.validate().is_err());
        d.capabilities = CAP_INSTRUMENT | CAP_NOTE_SLOTS | CAP_NOTE_EVENTS | CAP_INSTRUMENT_RESET;
        assert!(d.validate().is_ok());
    }

    #[test]
    fn audition_requires_transactional_history() {
        let mut d = valid_descriptor();
        d.capabilities |= CAP_AUDITION | CAP_PROCESS_HISTORY;
        assert!(d.validate().is_err());
        d.capabilities |= CAP_FINISH_BLOCK;
        assert!(d.validate().is_ok());
    }

    #[test]
    fn dynamics_meter_requires_committed_effect_and_finite_readings() {
        let mut d = valid_descriptor();
        d.capabilities |= CAP_DYNAMICS_METER;
        assert!(d.validate().is_err());
        d.capabilities |= CAP_PROCESS_HISTORY | CAP_FINISH_BLOCK;
        assert!(d.validate().is_ok());
        assert_eq!(std::mem::size_of::<AbiDynamicsMeter>(), 16);
        let meter = AbiDynamicsMeter::default();
        assert!(meter.is_valid());
        for v in [f32::NAN, f32::INFINITY, -1.0] {
            assert!(
                !AbiDynamicsMeter {
                    reduction_db: [0., v],
                    ..meter
                }
                .is_valid()
            );
            assert!(
                !AbiDynamicsMeter {
                    post_input_peak: v,
                    ..meter
                }
                .is_valid()
            );
        }
        assert!(
            !AbiDynamicsMeter {
                clipped: 2,
                ..meter
            }
            .is_valid()
        );
    }

    #[test]
    fn midi_requires_a_dedicated_zero_latency_parameter_only_descriptor() {
        let mut d = valid_descriptor();
        d.device_kind = DEVICE_KIND_MIDI_PROCESSOR;
        d.capabilities = MIDI_CAPABILITIES;
        d.max_state_bytes = 0;
        assert!(d.validate().is_ok());
        for malformed in [
            AbiDescriptor {
                capabilities: d.capabilities ^ CAP_TYPED_PARAMETERS,
                ..d
            },
            AbiDescriptor {
                capabilities: d.capabilities | CAP_AUDIO_EFFECT,
                ..d
            },
            AbiDescriptor {
                device_kind: DEVICE_KIND_INSTRUMENT,
                capabilities: d.capabilities | CAP_INSTRUMENT,
                ..d
            },
            AbiDescriptor {
                max_state_bytes: 1,
                ..d
            },
            AbiDescriptor {
                tail_frames: 1,
                ..d
            },
            AbiDescriptor {
                reported_latency_frames: 1,
                ..d
            },
        ] {
            assert_eq!(malformed.validate(), Err(AbiStatus::InvalidArg));
        }
    }

    #[test]
    fn fixed_width_c_abi_struct_sizes_are_explicit_and_stable() {
        assert_eq!(std::mem::size_of::<AbiMidiRequest>(), 280);
        assert_eq!(std::mem::size_of::<AbiMidiReply>(), 48);
        assert_eq!(std::mem::size_of::<AbiDescriptor>(), 192);
        assert_eq!(std::mem::size_of::<AbiParameterDescriptor>(), 96);
        assert_eq!(std::mem::size_of::<AbiParamEvent>(), 16);
        assert_eq!(std::mem::size_of::<AbiNoteEvent>(), 24);
        assert_eq!(std::mem::size_of::<AbiMidiEvent>(), 24);
        assert_eq!(std::mem::offset_of!(AbiMidiEvent, value), 20);
        assert_eq!(std::mem::size_of::<AbiProcessContext>(), 32);
        assert_eq!(std::mem::size_of::<AbiResourceDescriptor>(), 104);
        let valid_res = AbiResourceDescriptor {
            struct_size: std::mem::size_of::<AbiResourceDescriptor>() as u32,
            slot: 1,
            asset_id: 42,
            sample_rate: 44_100,
            channel_layout: RESOURCE_LAYOUT_STEREO_INTERLEAVED,
            frame_count: 512,
            derivation_version: 1,
            reserved: 0,
            content_sha256: [0x11; 32],
            derivation_sha256: [0x22; 32],
        };
        assert_eq!(valid_res.validate(), Ok(()));
        let mut bad_layout = valid_res;
        bad_layout.channel_layout = 99;
        assert_eq!(bad_layout.validate(), Err(AbiStatus::InvalidArg));
        let mut zero_frames = valid_res;
        zero_frames.frame_count = 0;
        assert_eq!(zero_frames.validate(), Err(AbiStatus::InvalidArg));
        assert_eq!(
            std::mem::size_of::<AbiWireRequestHeader>(),
            AbiWireRequestHeader::BYTE_LEN
        );
        assert_eq!(
            std::mem::size_of::<AbiWireReplyHeader>(),
            AbiWireReplyHeader::BYTE_LEN
        );
    }

    #[test]
    fn typed_flags_require_valid_binary_or_channel_domains() {
        let mut param = AbiParameterDescriptor {
            struct_size: std::mem::size_of::<AbiParameterDescriptor>() as u32,
            id: 1,
            min: 0.,
            max: 1.,
            default_value: 1.,
            flags: PARAM_BOOLEAN,
            name_len: 1,
            reserved: 0,
            name: [0; PACKAGE_ABI_MAX_PARAM_NAME_BYTES],
        };
        param.name[0] = b'x';
        assert_eq!(param.parameter_flags(0), Ok(0));
        assert_eq!(
            param.parameter_flags(CAP_TYPED_PARAMETERS),
            Ok(PARAM_BOOLEAN)
        );
        param.default_value = 0.5;
        assert!(param.parameter_flags(CAP_TYPED_PARAMETERS).is_err());
        param.default_value = 0.;
        param.max = 2.;
        assert!(param.parameter_flags(CAP_TYPED_PARAMETERS).is_err());
        param.max = 1.;
        param.flags = PARAM_CHANNEL_MODE;
        param.max = 3.;
        assert_eq!(
            param.parameter_flags(CAP_TYPED_PARAMETERS),
            Ok(PARAM_CHANNEL_MODE)
        );
        param.default_value = 1.5;
        assert!(param.parameter_flags(CAP_TYPED_PARAMETERS).is_err());
        param.default_value = 0.;
        param.flags = PARAM_CHOICE | PARAM_SETUP;
        assert!(param.parameter_flags(CAP_TYPED_PARAMETERS).is_err());
        assert_eq!(
            param.parameter_flags(CAP_TYPED_PARAMETERS | CAP_EFFECT_PREPARE),
            Ok(PARAM_CHOICE | PARAM_SETUP)
        );
        param.max = 0.;
        param.default_value = 0.;
        assert!(
            param
                .parameter_flags(CAP_TYPED_PARAMETERS | CAP_INSTRUMENT_PREPARE)
                .is_ok()
        );
        assert!(
            param
                .parameter_flags(CAP_TYPED_PARAMETERS | CAP_EFFECT_PREPARE)
                .is_err()
        );
        param.flags = PARAM_CHOICE;
        assert!(
            param
                .parameter_flags(CAP_TYPED_PARAMETERS | CAP_INSTRUMENT_PREPARE)
                .is_err()
        );
        param.max = 63.;
        assert_eq!(
            param.parameter_flags(CAP_TYPED_PARAMETERS),
            Ok(PARAM_CHOICE)
        );
        param.max = 64.;
        assert!(param.parameter_flags(CAP_TYPED_PARAMETERS).is_err());
        param.flags = PARAM_UNIT_MASK;
        assert!(param.parameter_flags(CAP_TYPED_PARAMETERS).is_err());
        param.flags = PARAM_LOG;
        assert!(param.parameter_flags(CAP_TYPED_PARAMETERS).is_err());
        param.max = 3.;
        param.flags = PARAM_CHANNEL_MODE | PARAM_STEREO_ONLY;
        assert!(param.parameter_flags(CAP_TYPED_PARAMETERS).is_err());
    }

    #[test]
    fn descriptor_validation_accepts_independent_versions_and_rejects_malformed_abi() {
        let desc = valid_descriptor();
        let (id, versions) = desc.validate().expect("valid descriptor");
        assert_eq!(id.as_str().unwrap(), "hex.pkg.utility");
        assert_eq!(
            versions,
            ManifestVersions {
                package_major: 1,
                package_minor: 4,
                package_patch: 7,
                state_version: 2,
                abi_version: 1,
                ui_version: 3,
            }
        );

        let mut bad_magic = desc;
        bad_magic.magic = 0xDEAD_BEEF;
        assert_eq!(bad_magic.validate(), Err(AbiStatus::InvalidArg));

        let mut bad_size = desc;
        bad_size.struct_size -= 4;
        assert_eq!(bad_size.validate(), Err(AbiStatus::SizeMismatch));

        let mut future_abi = desc;
        future_abi.abi_version = PACKAGE_ABI_VERSION_V1 + 1;
        assert_eq!(future_abi.validate(), Err(AbiStatus::UnsupportedAbi));

        let mut instrument_reset = desc;
        instrument_reset.capabilities |= CAP_INSTRUMENT_RESET;
        assert_eq!(instrument_reset.validate(), Err(AbiStatus::InvalidArg));
        let mut wide = desc;
        wide.parameter_count = PACKAGE_ABI_WIDE_PARAMS;
        assert!(wide.validate().is_err());
        wide.capabilities |= CAP_WIDE_PARAMETERS;
        assert!(wide.validate().is_ok());
        let block = AbiProcessContext::new(48000, 1, wide.parameter_count, 0);
        assert!(block.validate().is_err());
        assert!(block.validate_for_capabilities(wide.capabilities).is_ok());
        wide.parameter_count += 1;
        assert!(wide.validate().is_err());
        let mut keyed = desc;
        keyed.capabilities |= CAP_STEREO_SIDECHAIN;
        assert!(keyed.validate().is_ok());
        keyed.device_kind = DEVICE_KIND_INSTRUMENT;
        keyed.capabilities = CAP_INSTRUMENT | CAP_STEREO_SIDECHAIN;
        assert!(keyed.validate().is_err());

        let mut unknown_cap = desc;
        unknown_cap.capabilities |= 1 << 63;
        assert_eq!(unknown_cap.validate(), Err(AbiStatus::UnsupportedAbi));

        let mut conflicting_latency = desc;
        conflicting_latency.reported_latency_frames = 16;
        assert_eq!(conflicting_latency.validate(), Err(AbiStatus::InvalidArg));

        let mut trailing_garbage = desc;
        trailing_garbage.type_id[desc.type_id_len as usize] = b'x';
        assert_eq!(trailing_garbage.validate(), Err(AbiStatus::InvalidArg));
    }

    #[test]
    fn preparation_requires_borrowed_instrument_resources_and_an_isolated_call() {
        let mut desc = valid_descriptor();
        desc.capabilities |= CAP_RESOURCE_PREPARE | CAP_BORROWED_RESOURCES;
        assert_eq!(desc.validate(), Err(AbiStatus::InvalidArg));
        desc.device_kind = DEVICE_KIND_INSTRUMENT;
        desc.capabilities = CAP_INSTRUMENT
            | CAP_NOTE_EVENTS
            | CAP_PARAMETER_EVENTS
            | CAP_RESOURCE_PREPARE
            | CAP_ZERO_LATENCY;
        assert_eq!(desc.validate(), Err(AbiStatus::InvalidArg));
        desc.capabilities |= CAP_BORROWED_RESOURCES;
        assert!(desc.validate().is_ok());
        let mut timed = desc;
        timed.capabilities |= CAP_RESOURCE_TAIL;
        assert_eq!(timed.validate(), Err(AbiStatus::InvalidArg));
        timed.capabilities |= CAP_PREPARED_TAIL | CAP_INSTRUMENT_PREPARE | CAP_TYPED_PARAMETERS;
        assert!(timed.validate().is_ok());
        timed.capabilities |= CAP_STATE_PERSISTENCE;
        assert!(timed.validate().is_ok());
        timed.capabilities &= !CAP_RESOURCE_PREPARE;
        assert_eq!(timed.validate(), Err(AbiStatus::InvalidArg));
        let mut call = AbiProcessContext::new(48000, 1, 0, 0);
        call.flags = PROCESS_PREPARE_RESOURCES;
        assert!(call.validate_for_capabilities(desc.capabilities).is_ok());
        assert!(
            call.validate_for_capabilities(CAP_BORROWED_RESOURCES)
                .is_err()
        );
        for malformed in [
            AbiProcessContext { frames: 2, ..call },
            AbiProcessContext {
                note_event_count: 1,
                ..call
            },
            AbiProcessContext {
                param_event_count: 1,
                ..call
            },
            AbiProcessContext {
                flags: PROCESS_RESET | call.flags,
                ..call
            },
        ] {
            assert!(
                malformed
                    .validate_for_capabilities(desc.capabilities)
                    .is_err()
            );
        }
    }

    #[test]
    fn wire_headers_and_pcm_validation_reject_invalid_frames_and_non_finite_samples() {
        let req = AbiWireRequestHeader {
            magic: PACKAGE_ABI_MAGIC,
            abi_version: PACKAGE_ABI_VERSION_V1,
            opcode: WIRE_OP_PROCESS,
            instance_id: 7,
            payload_bytes: 1024,
            reserved: 0,
        };
        let encoded = req.encode();
        assert_eq!(AbiWireRequestHeader::decode(&encoded), Ok(req));

        let mut oversized = req;
        oversized.payload_bytes = PACKAGE_ABI_MAX_WIRE_PAYLOAD_BYTES + 1;
        assert_eq!(
            AbiWireRequestHeader::decode(&oversized.encode()),
            Err(AbiStatus::InvalidArg)
        );

        assert_eq!(validate_pcm_output(&[[0.25, -0.5], [1.0, 0.0]]), Ok(()));
        assert_eq!(
            validate_pcm_output(&[[0.0, f32::NAN]]),
            Err(AbiStatus::InvalidOutput)
        );
        assert_eq!(
            validate_pcm_output(&[[f32::INFINITY, 0.0]]),
            Err(AbiStatus::InvalidOutput)
        );

        let env = PackageIdentityEnvelope {
            publisher_id: "hex.factory".to_owned(),
            type_id: "hex.pkg.utility".to_owned(),
            package_major: 1,
            package_minor: 2,
            package_patch: 3,
            state_version: 1,
            abi_version: PACKAGE_ABI_VERSION_V1,
            ui_version: 2,
            package_sha256: [0xAB; 32],
        };
        let raw = [1u8, 2, 3, 4, 5];
        let encoded_env = env.encode_with_raw_state(&raw).expect("encode envelope");
        let (decoded_env, decoded_raw) =
            PackageIdentityEnvelope::decode_with_raw_state(&encoded_env).expect("decode envelope");
        assert_eq!(decoded_env, env);
        assert_eq!(decoded_raw, &raw);
        assert_eq!(
            PackageIdentityEnvelope::decode_with_raw_state(&encoded_env[..10]),
            Err(DeviceContractError::MalformedState)
        );
    }

    #[test]
    fn abi_note_event_validate_enforces_per_kind_sentinel_and_timbre_rules() {
        let base = AbiNoteEvent {
            sample_offset: 0,
            kind: NOTE_EVENT_ON,
            note: 60,
            channel: 0,
            reserved0: 0,
            velocity: 0.75,
            detune_cents: 0.0,
            reserved1: 0,
        };
        assert_eq!(base.validate(8), Ok(()));
        assert_eq!(
            AbiNoteEvent {
                note: NOTE_EVENT_CHANNEL_WIDE,
                ..base
            }
            .validate(8),
            Err(AbiStatus::InvalidArg)
        );
        assert_eq!(
            AbiNoteEvent {
                kind: NOTE_EVENT_OFF,
                note: NOTE_EVENT_CHANNEL_WIDE,
                ..base
            }
            .validate(8),
            Err(AbiStatus::InvalidArg)
        );

        for kind in [
            NOTE_EVENT_PITCH_BEND,
            NOTE_EVENT_PRESSURE,
            NOTE_EVENT_ALL_NOTES_OFF,
        ] {
            assert_eq!(
                AbiNoteEvent {
                    kind,
                    note: NOTE_EVENT_CHANNEL_WIDE,
                    ..base
                }
                .validate(8),
                Ok(())
            );
            assert_eq!(
                AbiNoteEvent {
                    kind,
                    note: 128,
                    ..base
                }
                .validate(8),
                Err(AbiStatus::InvalidArg)
            );
            assert_eq!(
                AbiNoteEvent {
                    kind,
                    note: NOTE_EVENT_CHANNEL_WIDE,
                    channel: 16,
                    ..base
                }
                .validate(8),
                Err(AbiStatus::InvalidArg)
            );
        }

        // CC74 NoteTimbre encodes target MIDI pitch (0..=127) in `channel`.
        assert_eq!(
            AbiNoteEvent {
                kind: NOTE_EVENT_CC,
                note: NOTE_EVENT_CC_TIMBRE,
                channel: 60,
                ..base
            }
            .validate(8),
            Ok(())
        );
        assert_eq!(
            AbiNoteEvent {
                kind: NOTE_EVENT_CC,
                note: NOTE_EVENT_CC_TIMBRE,
                channel: 128,
                ..base
            }
            .validate(8),
            Err(AbiStatus::InvalidArg)
        );
        // Non-CC74 CCs still require MIDI channel 0..=15.
        assert_eq!(
            AbiNoteEvent {
                kind: NOTE_EVENT_CC,
                note: 1,
                channel: 16,
                ..base
            }
            .validate(8),
            Err(AbiStatus::InvalidArg)
        );
    }
}
