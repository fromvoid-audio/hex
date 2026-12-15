#ifndef HEX_DEVICE_ABI_V1_H
#define HEX_DEVICE_ABI_V1_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define HEX_PACKAGE_ABI_MAGIC 0x48455844u
#define HEX_PACKAGE_ABI_VERSION_V1 1u
#define HEX_PACKAGE_ABI_MAX_FRAMES 512u
#define HEX_PACKAGE_ABI_MAX_PARAMS 64u
/* Opt-in effects and instruments may expose and receive up to 640 parameter changes
   at one sample. Existing modules retain the original 64-entry limits. */
#define HEX_CAP_WIDE_PARAMETERS (1ull << 15)
#define HEX_PACKAGE_ABI_WIDE_PARAMS 640u
#define HEX_PACKAGE_ABI_MAX_PARAM_EVENTS 64u
#define HEX_PACKAGE_ABI_MAX_NOTE_EVENTS 64u
#define HEX_PACKAGE_ABI_MAX_RESOURCES 128u
#define HEX_PACKAGE_ABI_MAX_PARAM_NAME_BYTES 64u
#define HEX_PACKAGE_ABI_MAX_STATE_BYTES 4096u
#define HEX_PACKAGE_ABI_MAX_TYPE_ID_BYTES 128u

#define HEX_RESOURCE_LAYOUT_MONO 1u
#define HEX_RESOURCE_LAYOUT_STEREO_INTERLEAVED 2u

#define HEX_DEVICE_KIND_AUDIO_EFFECT 1u
#define HEX_DEVICE_KIND_INSTRUMENT 2u
#define HEX_DEVICE_KIND_MIDI_PROCESSOR 3u
#define HEX_CAP_MIDI_PROCESSOR (1ull << 20)
#define HEX_MIDI_CAPABILITIES (HEX_CAP_MIDI_PROCESSOR | HEX_CAP_ZERO_LATENCY | HEX_CAP_PARAMETER_EVENTS | HEX_CAP_TYPED_PARAMETERS | HEX_CAP_NOTE_EVENTS)

#define HEX_CAP_AUDIO_EFFECT (1ull << 0)
/* Reset voices before the next block's events, with fresh parameter targets. */
#define HEX_CAP_INSTRUMENT_RESET (1ull << 16)
/* Export hex_device_abi_v1_prepare. Input is the complete descriptor-order
   table. Return descriptor latency. Setup controls receive no process events. */
/* Combined with HEX_CAP_STATE_PERSISTENCE, each fresh instance receives
 * nonempty set_state before the full bank, then resource binding. Empty
 * state uses create defaults. A failed stage rejects the instance. */
#define HEX_CAP_INSTRUMENT_PREPARE (1ull << 17)
/* Requires HEX_CAP_INSTRUMENT_PREPARE. The last prepare argument then
   points to two writable uint32_t values: latency and maximum release in
   frames at the current rate. Release must not exceed descriptor.tail_frames. */
#define HEX_CAP_PREPARED_TAIL (1ull << 18)
/* Instruments only. Requires BORROWED_RESOURCES. After state and parameter
 * setup, process_with_resources gets one silent frame on control, no events
 * and only this flag. Validate or derive bounded state without advancing time.
 * Return failure to refuse admission. Never retain the views or PCM pointers. */
#define HEX_CAP_RESOURCE_PREPARE (1ull << 19)
/* Requires RESOURCE_PREPARE and PREPARED_TAIL. After resource setup, the
 * host calls prepare with count zero. Do not read values or mutate state.
 * Return final timing within descriptor bounds, including for empty slots. */
#define HEX_CAP_RESOURCE_TAIL (1ull << 21)
#define HEX_PROCESS_PREPARE_RESOURCES 8u
#define HEX_CAP_INSTRUMENT (1ull << 1)
#define HEX_CAP_PARAMETER_EVENTS (1ull << 2)
#define HEX_CAP_NOTE_EVENTS (1ull << 3)
#define HEX_CAP_ZERO_LATENCY (1ull << 4)
#define HEX_CAP_STATE_PERSISTENCE (1ull << 5)
#define HEX_CAP_NOTE_EXPRESSION (1ull << 6)
#define HEX_CAP_CHANNEL_EXPRESSION (1ull << 7)
#define HEX_CAP_BORROWED_RESOURCES (1ull << 8)
#define HEX_CAP_STEREO_SIDECHAIN (1ull << 9)
#define HEX_CAP_TYPED_PARAMETERS (1ull << 10)
/* With HEX_CAP_TYPED_PARAMETERS, flags=0 is linear float. For a boolean
 * declare min=0, max=1 and default and event values of exactly 0 or 1. */
#define HEX_PARAM_BOOLEAN 1u
/* Choice range 0..N-1, 2..64 names (1 allowed for instrument setup only).
   parameter_descriptor receives
   HEX_CHOICE_QUERY | (index << 8) | choice. Return the same ID with
   the choice label as name and a valid descriptor. */
#define HEX_PARAM_CHOICE 32u
#define HEX_CHOICE_QUERY (1u << 31)
#define HEX_PARAM_LOG 64u
/* Unit index shifted by 8: none, linear, db, hz, ms, %, dbfs, oct, °, deg, s, bit, ct, st, turns, x. */
#define HEX_PARAM_UNIT(i) ((i) << 8)
/* Requires history. PROCESS_SNAPSHOT begins a transaction. The matching
   void hex_device_abi_v1_finish_block(void*, uint32_t commit) ends it
   synchronously instead of deferring restore to the next process call. */
#define HEX_CAP_FINISH_BLOCK (1ull << 12)
/* Optional effect export hex_device_abi_v1_audition requires HEX_CAP_FINISH_BLOCK. Query operations never mutate.
 * CAN_SELECT returns 0 or 1. REQUESTED returns 0 or 1 + index + (lane << 32)
 * using uint64_t arithmetic. Commands return zero and must not fail. */
#define HEX_CAP_AUDITION (1ull << 23)
/* Instrument note-on/off and per-note pressure/bend carry a held slot in
   channel (0..15). Per-note CC74 carries 16 + slot. Release frees the slot.
   Requires note events and either channel expression or instrument reset. */
#define HEX_CAP_NOTE_SLOTS (1ull << 24)
#define HEX_NOTE_SLOT_COUNT 16u
/* Per-note pitch and timbre only. HEX_CAP_NOTE_EXPRESSION also accepts pressure. */
#define HEX_CAP_NOTE_PITCH_TIMBRE (1ull << 25)
/* Control-only, before state, parameter and PCM preparation. Export
   int32_t hex_device_abi_v1_tuning(void *instance, const double *hz);
   Borrow 128 positive finite frequencies in MIDI key order for this call.
   Note-on detune is zero when the host supplies this table. */
#define HEX_CAP_INSTRUMENT_TUNING (1ull << 26)
/* Read-only check followed by delivery immediately before each process call.
   Both functions must be realtime-safe. Copy the clock, never retain it.
   int32_t hex_device_abi_v1_check_clock(const void *, const HexAbiInstrumentClock *);
   void hex_device_abi_v1_instrument_clock(void *, const HexAbiInstrumentClock *); */
#define HEX_CAP_INSTRUMENT_CLOCK (1ull << 27)
/* Optional note instrument twin exports. For matching module, sample rate
 * and resource identities, can_copy returns 1 for compatible immutable
 * configurations, 0 otherwise. Its answer must survive render and reset.
 * After success copy all future-sample history, including held and released
 * voices and live targets. Do not retain source pointers or modify the source.
 * Both calls run synchronously on audio, bounded, allocation-free and infallible.
 * uint32_t hex_device_abi_v1_can_copy_history(const void *dst, const void *src);
 * void hex_device_abi_v1_copy_history(void *dst, const void *src); */
#define HEX_CAP_INSTRUMENT_HISTORY (1ull << 28)
/* Requires parameter events. Copy synchronously, retain until replaced.
 * In ascending live parameter ID order (excluding setup), slot i uses
 * bit i%64 of word i/64. A set bit means direct sample-rate modulation.
 * void hex_device_abi_v1_instrument_modulation(void *, const uint64_t (*)[10]); */
#define HEX_CAP_INSTRUMENT_MODULATION (1ull << 29)
/* Control only, after tuning and before bank preparation. A nonzero source
 * may have no mapped target (parameter zero). Amount and endpoints in [-1,1].
 * int32_t hex_device_abi_v1_prepare_pressure(void *, const HexAbiPressureRoute *); */
#define HEX_CAP_INSTRUMENT_PRESSURE (1ull << 30)
/* Requires slots and first-frame reset. Before each nonempty event chunk,
 * copy the event-aligned IDs (zero for channel-wide events), replacing slots.
 * Only the prefix corresponding to note_event_count applies. Readback is
 * synchronous, bounded and allocation-free, with immutable capacity 1..64
 * and a sorted unique nonzero prefix including active release tails.
 * void hex_device_abi_v1_note_identities(void *, const uint64_t (*)[64]);
 * int32_t hex_device_abi_v1_voice_status(const void *, HexAbiVoiceStatus *); */
#define HEX_CAP_VOICE_IDENTITIES (1ull << 31)
/* Requires voice identities. Copy the ordered prefix synchronously before
 * process, including count zero. Advance both original ramps by the supplied
 * frame offset. Zero attenuation span and fields mean no attenuation.
 * void hex_device_abi_v1_occurrence_gains(void *, const HexAbiGainBatch *, uint64_t); */
#define HEX_CAP_OCCURRENCE_GAINS (1ull << 32)
typedef struct {
    uint64_t id;
    double start, end;
    uint64_t span, offset;
    double attenuation_start, attenuation_end;
    uint64_t attenuation_span, attenuation_offset;
} HexAbiOccurrenceGain;
typedef struct {
    uint32_t count, automated; /* 1 for parameter automation, 0 for prepared playback */
    HexAbiOccurrenceGain gains[128];
} HexAbiGainBatch;
/* Requires occurrence gains. Report the prepared event limit (1..259).
 * Append these extra IDs after 64 and extra gains after 128 before each
 * process call. Zero counts clear both extensions. Copy synchronously.
 * uint32_t hex_device_abi_v1_event_limit(const void *);
 * void hex_device_abi_v1_dense_notes(void *, const HexAbiDenseNotes *); */
#define HEX_CAP_DENSE_NOTES (1ull << 33)
typedef struct {
    uint32_t id_count, gain_count;
    uint64_t ids[195];
    HexAbiOccurrenceGain gains[195];
} HexAbiDenseNotes;
typedef struct {
    uint32_t capacity, steals_releasing, count, reserved;
    uint64_t ids[64];
} HexAbiVoiceStatus;
typedef struct {
    uint64_t source;
    uint32_t parameter;
    float amount;
    float range[2];
} HexAbiPressureRoute;
typedef struct HexAbiInstrumentClock {
    uint32_t frames;
    uint32_t transport; /* 0 unknown, 1 stopped, 2 running */
    uint64_t beats[513]; /* Q32.32 performance beats 0..frames inclusive, UINT64_MAX unknown */
} HexAbiInstrumentClock;
#define HEX_AUDITION_CAN_SELECT 0u
#define HEX_AUDITION_REQUESTED 1u
#define HEX_AUDITION_SELECT 2u
#define HEX_AUDITION_RELEASE 3u
#define HEX_AUDITION_CANCEL 4u
#define HEX_AUDITION_RESET 5u /* synchronous full processor reset */
typedef uint64_t (*HexAuditionFn)(void *, uint32_t op, uint32_t index, uint8_t lane);

/* Effect only. Requires HEX_CAP_FINISH_BLOCK. Drain after commit, never
   retain the output or allocate. Report 1 for a reading, 0 for none. */
#define HEX_CAP_DYNAMICS_METER (1ull << 22)
typedef struct {
    float reduction_db[2]; /* positive attenuation, left then right */
    float post_input_peak; /* linear detector peak */
    uint32_t clipped;      /* 0 or 1 */
} HexAbiDynamicsMeter;
typedef uint32_t (*HexTakeDynamicsMeterFn)(void *, HexAbiDynamicsMeter *);

/* Before each effect chunk, copy the borrowed frames for the following
   process call. Count zero means no clock. Zero tempo means unavailable. */
#define HEX_CAP_EFFECT_CLOCK (1ull << 13)
/* On control, hex_device_abi_v1_prepare receives descriptor-order values
   and reports latency in frames (0..4096). No opaque state or zero-latency
   flag. One choice can be setup-only and cannot receive automation. */
#define HEX_CAP_EFFECT_PREPARE (1ull << 14)
#define HEX_PARAM_SETUP (1u << 16)
typedef int32_t (*HexPrepareFn)(void *, const float *, uint32_t, uint32_t *);
typedef struct HexAbiClockFrame {
    uint64_t beat_q32;
    uint32_t tempo_micro_bpm;
    uint32_t beat_available;
} HexAbiClockFrame;
typedef void (*HexClockFn)(void *, const HexAbiClockFrame *, uint32_t);
#define HEX_PARAM_CHANNEL_MODE 2u /* 0 stereo, 1 left, 2 right, 3 swap */
#define HEX_PARAM_AMPLITUDE 4u /* linear, displayed in dB */
#define HEX_PARAM_HZ 8u
#define HEX_PARAM_STEREO_ONLY 16u /* modifier: requires a single channel mode */
/* Effects opting in must export both symbols below, keep all history inline
 * or preallocated, and perform bounded, allocation-free copies and queries.
 * Copy includes the live parameter table and last snapshot. No pointers may
 * escape. tail_frames=UINT32_MAX means unbounded for these modules only. */
typedef void (*HexCopyHistoryFn)(void* destination, const void* source);
typedef uint32_t (*HexIsQuietFn)(const void* instance);
#define HEX_COPY_HISTORY_SYMBOL "hex_device_abi_v1_copy_history"
#define HEX_IS_QUIET_SYMBOL "hex_device_abi_v1_is_quiet"
#define HEX_CAP_PROCESS_HISTORY (1ull << 11)
#define HEX_PROCESS_RESTORE 2u /* restore DSP history only, retain live parameter table */
#define HEX_PROCESS_SNAPSHOT 4u /* save DSP history after restore/reset and before events */
#define HEX_PROCESS_RESET 1u /* clear history before applying this block's events */

#define HEX_NOTE_EVENT_ON 1u
#define HEX_NOTE_EVENT_OFF 2u
#define HEX_NOTE_EVENT_PITCH_BEND 3u
#define HEX_NOTE_EVENT_PRESSURE 4u
#define HEX_NOTE_EVENT_CC 5u
#define HEX_NOTE_EVENT_ALL_NOTES_OFF 6u

enum {
    HEX_ABI_OK = 0,
    HEX_ABI_INVALID_ARG = 1,
    HEX_ABI_UNSUPPORTED_ABI = 2,
    HEX_ABI_SIZE_MISMATCH = 3,
    HEX_ABI_INVALID_RATE = 4,
    HEX_ABI_INVALID_FRAMES = 5,
    HEX_ABI_INVALID_STATE = 6,
    HEX_ABI_INVALID_OUTPUT = 7,
    HEX_ABI_ALLOCATION_FAILED = 8,
    HEX_ABI_INTERNAL_FAULT = 9
};

typedef struct HexAbiDescriptor {
    uint32_t struct_size;
    uint32_t magic;
    uint32_t abi_version;
    uint32_t device_kind;
    uint32_t state_version;
    uint32_t ui_version;
    uint16_t package_major;
    uint16_t package_minor;
    uint16_t package_patch;
    uint16_t reserved0;
    uint64_t capabilities;
    uint32_t reported_latency_frames;
    uint32_t tail_frames;
    uint32_t parameter_count;
    uint32_t max_state_bytes;
    uint32_t type_id_len;
    uint32_t reserved1;
    uint8_t type_id[HEX_PACKAGE_ABI_MAX_TYPE_ID_BYTES];
} HexAbiDescriptor;

typedef struct HexAbiParameterDescriptor {
    uint32_t struct_size;
    uint32_t id;
    float min;
    float max;
    float default_value;
    uint32_t flags;
    uint32_t name_len;
    uint32_t reserved;
    uint8_t name[HEX_PACKAGE_ABI_MAX_PARAM_NAME_BYTES];
} HexAbiParameterDescriptor;

typedef struct HexAbiParamEvent {
    uint32_t sample_offset;
    uint32_t parameter_id;
    float value;
    uint32_t reserved;
} HexAbiParamEvent;

/* Processor records use a nonzero occurrence for ON/OFF and per-note
 * pressure, timbre and bend. ON carries pitch and velocity, CC carries
 * controller and value. Note bend uses cents (+/-9600). Both channel bend
 * tags use -8192..8191 and retain their distinct host semantics. All unused
 * fields are zero. Offsets are relative to the current block. */
typedef struct HexAbiMidiEvent {
    uint64_t occurrence_id;
    uint32_t frame_offset;
    uint32_t kind;
    uint32_t key;
    int32_t value;
} HexAbiMidiEvent;
#define HEX_MIDI_ON 1u
#define HEX_MIDI_OFF 2u
#define HEX_MIDI_PRESSURE 3u
#define HEX_MIDI_TIMBRE 4u
#define HEX_MIDI_NOTE_BEND 5u
#define HEX_MIDI_CC 6u
#define HEX_MIDI_BEND 7u
#define HEX_MIDI_CHANNEL_PRESSURE 8u
#define HEX_MIDI_WHEEL 9u
#define HEX_MIDI_EXPRESSION_BEND 10u

/* MIDI packages export hex_device_abi_v1_midi in addition to the base
 * entry. Use exactly HEX_MIDI_CAPABILITIES. No raw state, tail or audio.
 * PREPARE receives the complete parameter bank and returns runtime_version,
 * twin_bytes (including all module storage), max_input/output/active/work.
 * PREFLIGHT and PREFLIGHT_FLUSH must be read only and predict count.
 * PROCESS and FLUSH must then succeed and return count, work and events.
 * FLUSH uses offset. STATUS reports active, quiet and pending empty work.
 * CAN_COPY reports compatible for a read-only source. COPY must reproduce
 * all history from that compatible source. RESET clears history. NARROW
 * uses offset as an active ceiling and reports compatible if enforced.
 * All pointers expire on return. No allocations or blocking after PREPARE.
 * Only PROCESS/FLUSH receive output. Input exists for nonzero input_count.
 * Query id zero for beat Q32.32 at offsets 0..frames (UINT64_MAX absent).
 * Positive parameter IDs return float bits plus one, or zero if absent.
 * The query must be synchronous, on the calling thread, within this call.
 */
#define HEX_MIDI_MAX_EVENTS 259u
#define HEX_MIDI_PREPARE 1u
#define HEX_MIDI_PREFLIGHT 2u
#define HEX_MIDI_PROCESS 3u
#define HEX_MIDI_PREFLIGHT_FLUSH 4u
#define HEX_MIDI_FLUSH 5u
#define HEX_MIDI_STATUS 6u
#define HEX_MIDI_RESET 7u
#define HEX_MIDI_CAN_COPY 8u
#define HEX_MIDI_COPY 9u
#define HEX_MIDI_NARROW 10u

typedef struct HexAbiMidiRequest {
    uint32_t op, frames, input_count, output_capacity, offset, parameter_count;
    float parameters[HEX_PACKAGE_ABI_MAX_PARAMS];
} HexAbiMidiRequest;
typedef struct HexAbiMidiReply {
    uint32_t runtime_version, twin_bytes, max_input, max_output, max_active, max_work;
    uint32_t count, work, active, quiet, pending, compatible;
} HexAbiMidiReply;
typedef uint64_t (*HexMidiQueryFn)(const void *context, uint32_t id, uint32_t offset);
typedef int32_t (*HexMidiFn)(void *instance, const void *source,
    const HexAbiMidiRequest *request, HexAbiMidiReply *reply,
    const HexAbiMidiEvent *input, HexAbiMidiEvent *output,
    const void *context, HexMidiQueryFn query);

typedef struct HexAbiNoteEvent {
    uint32_t sample_offset;
    uint32_t kind;
    uint8_t note;
    uint8_t channel;
    uint16_t reserved0;
    float velocity;
    float detune_cents;
    uint32_t reserved1;
} HexAbiNoteEvent;

typedef struct HexAbiProcessContext {
    uint32_t struct_size;
    uint32_t abi_version;
    uint32_t sample_rate;
    uint32_t frames;
    uint32_t param_event_count;
    uint32_t note_event_count;
    uint32_t flags;
    uint32_t reserved;
} HexAbiProcessContext;

/* Only effects advertising HEX_CAP_STEREO_SIDECHAIN receive this extension
 * on both process entries. Check base.struct_size against sizeof(HexAbiSidechainContext)
 * before casting the context. The key is interleaved stereo for base.frames
 * frames, aligned to the main input, or NULL for silence. Never retain it. */
typedef struct HexAbiSidechainContext {
    HexAbiProcessContext base;
    const float* key_stereo;
} HexAbiSidechainContext;

typedef struct HexAbiVtableV1 {
    uint32_t struct_size;
    uint32_t abi_version;
    int32_t (*describe)(HexAbiDescriptor* out_descriptor);
    int32_t (*parameter_descriptor)(uint32_t index, HexAbiParameterDescriptor* out_param);
    int32_t (*create)(uint32_t sample_rate, void** out_instance);
    void (*destroy)(void* instance);
    int32_t (*set_state)(void* instance, const uint8_t* bytes, uint32_t len);
    int32_t (*get_state)(const void* instance, uint8_t* out_bytes, uint32_t capacity, uint32_t* out_len);
    int32_t (*process)(
        void* instance,
        const HexAbiProcessContext* ctx,
        const float* in_interleaved_stereo,
        float* out_interleaved_stereo,
        const HexAbiParamEvent* param_events,
        const HexAbiNoteEvent* note_events
    );
} HexAbiVtableV1;

/* Single exported symbol negotiated by the host loader. */
typedef int32_t (*HexDeviceAbiEntryFn)(uint32_t requested_abi_version, HexAbiVtableV1* out_vtable);

#define HEX_DEVICE_ABI_ENTRY_SYMBOL "hex_device_abi_v1_entry"

/* Optional borrowed immutable PCM resource extension (#3002).
 * Modules declaring HEX_CAP_BORROWED_RESOURCES must export
 * HEX_DEVICE_ABI_RESOURCES_ENTRY_SYMBOL. The `samples` pointer is strictly
 * read-only and valid ONLY for the duration of the single call; modules must
 * never cache, retain, free, or mutate it. */
typedef struct HexAbiResourceDescriptor {
    uint32_t struct_size;
    uint32_t slot;
    uint64_t asset_id;
    uint32_t sample_rate;
    uint32_t channel_layout;
    uint64_t frame_count;
    uint32_t derivation_version;
    uint32_t reserved;
    uint8_t content_sha256[32];
    uint8_t derivation_sha256[32];
} HexAbiResourceDescriptor;

typedef struct HexAbiResourceView {
    HexAbiResourceDescriptor meta;
    const float* samples;
} HexAbiResourceView;

typedef int32_t (*HexDeviceProcessWithResourcesFn)(
    void* instance,
    const HexAbiProcessContext* ctx,
    const float* in_interleaved_stereo,
    float* out_interleaved_stereo,
    const HexAbiParamEvent* param_events,
    const HexAbiNoteEvent* note_events,
    const HexAbiResourceView* resources,
    uint32_t resource_count
);

typedef struct HexAbiResourceVtableV1 {
    uint32_t struct_size;
    uint32_t abi_version;
    HexDeviceProcessWithResourcesFn process_with_resources;
} HexAbiResourceVtableV1;

typedef int32_t (*HexDeviceAbiResourcesEntryFn)(
    uint32_t requested_abi_version,
    HexAbiResourceVtableV1* out_vtable
);

#define HEX_DEVICE_ABI_RESOURCES_ENTRY_SYMBOL "hex_device_abi_v1_resources_entry"

#ifdef __cplusplus
}
#endif

#endif
