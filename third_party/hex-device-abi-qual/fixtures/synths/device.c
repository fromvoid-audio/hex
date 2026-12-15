#include "hex_device_abi_v1.h"
#include <stdbool.h>
#include <math.h>
#include <stdlib.h>
#include <string.h>

static const uint8_t source_id[128] = SOURCE_ID;
static const char type_id[] = PACKAGE_ID;
typedef struct Synth Synth;
extern uint32_t synth_count(const uint8_t (*)[128]);
extern bool synth_param(const uint8_t (*)[128], uint32_t, HexAbiParameterDescriptor *);
extern Synth *synth_new(const uint8_t (*)[128], uint32_t, double (*)[128]);
extern void synth_free(Synth *);
extern bool synth_render(Synth *, float (*)[512][2], uint32_t, const HexAbiParamEvent (*)[HEX_PACKAGE_ABI_WIDE_PARAMS], uint32_t, const HexAbiNoteEvent (*)[259], uint32_t, uint32_t, const HexAbiResourceView *(*)[64], uint32_t, uint32_t *, const double (*)[128], const HexAbiInstrumentClock *, const uint64_t (*)[259], const HexAbiGainBatch *, uint64_t, const HexAbiDenseNotes *);
extern uint32_t synth_event_limit(const Synth *);
extern bool synth_status(const Synth *, HexAbiVoiceStatus *);

typedef struct {
    Synth *synth;
    uint32_t rate, tail;
    double hz[128];
    uint64_t ids[259];
    HexAbiDenseNotes dense;
    HexAbiGainBatch gains;
    uint64_t gain_offset;
#if CLOCKED
    HexAbiInstrumentClock clock;
#endif
#if STATEFUL
    uint8_t setup[HEX_PACKAGE_ABI_MAX_STATE_BYTES];
    uint32_t setup_len;
#endif
    HexAbiPressureRoute pressure;
    float initial[HEX_PACKAGE_ABI_WIDE_PARAMS];
    HexAbiParamEvent params[HEX_PACKAGE_ABI_WIDE_PARAMS];
    HexAbiNoteEvent notes[259];
    float audio[512][2];
} Instance;

#if MODULATION
int32_t hex_device_abi_v1_prepare_pressure(void *instance, const HexAbiPressureRoute *route) {
    if (!instance || !route || !route->source ||
        (route->parameter && (route->parameter < 29 || route->parameter > 32)))
        return HEX_ABI_INVALID_ARG;
    ((Instance *)instance)->pressure = *route;
    return HEX_ABI_OK;
}

extern void synth_modulation(Synth *, const uint64_t (*)[10]);
void hex_device_abi_v1_instrument_modulation(void *instance, const uint64_t (*mask)[10]) {
    if (instance && mask) synth_modulation(((Instance *)instance)->synth, mask);
}
#endif

extern bool synth_compatible(const Synth *, const Synth *);
extern void synth_copy(Synth *, const Synth *);

uint32_t hex_device_abi_v1_can_copy_history(const void *destination, const void *source) {
    const Instance *a = destination, *b = source;
    return a && b && a->rate == b->rate && a->tail == b->tail
        && !memcmp(a->hz, b->hz, sizeof(a->hz))
        && !memcmp(&a->pressure, &b->pressure, sizeof(a->pressure))
        && !memcmp(a->initial, b->initial, sizeof(a->initial))
#if STATEFUL
        && a->setup_len == b->setup_len && !memcmp(a->setup, b->setup, a->setup_len)
#endif
        && synth_compatible(a->synth, b->synth);
}

void hex_device_abi_v1_copy_history(void *destination, const void *source) {
    Instance *a = destination;
    const Instance *b = source;
    synth_copy(a->synth, b->synth);
}

static int32_t describe(HexAbiDescriptor *d) {
    if (!d) return HEX_ABI_INVALID_ARG;
    *d = (HexAbiDescriptor){
        .struct_size = sizeof(*d), .magic = HEX_PACKAGE_ABI_MAGIC,
        .abi_version = 1, .device_kind = HEX_DEVICE_KIND_INSTRUMENT,
        .state_version = 1, .ui_version = 1, .package_major = 1, .package_patch = PACKAGE_PATCH,
        .capabilities = HEX_CAP_INSTRUMENT | HEX_CAP_NOTE_EVENTS | HEX_CAP_ZERO_LATENCY |
            (MODULATION ? HEX_CAP_INSTRUMENT_PRESSURE | HEX_CAP_INSTRUMENT_MODULATION : 0) |
            (CLOCKED ? HEX_CAP_INSTRUMENT_CLOCK : 0) |
            HEX_CAP_INSTRUMENT_HISTORY | HEX_CAP_INSTRUMENT_TUNING | HEX_CAP_NOTE_SLOTS | (PITCH_TIMBRE ? HEX_CAP_NOTE_PITCH_TIMBRE : 0) |
            (EXPRESSIVE ? HEX_CAP_NOTE_EXPRESSION : 0) |
            (PREPARE ? HEX_CAP_INSTRUMENT_PREPARE | HEX_CAP_PREPARED_TAIL : 0) |
            (BORROWED ? HEX_CAP_BORROWED_RESOURCES | HEX_CAP_RESOURCE_PREPARE : 0) |
            (RESOURCE_TAIL ? HEX_CAP_RESOURCE_TAIL : 0) |
            (STATEFUL ? HEX_CAP_STATE_PERSISTENCE : 0) |
            (WIDE ? HEX_CAP_WIDE_PARAMETERS : 0) |
            HEX_CAP_DENSE_NOTES | HEX_CAP_OCCURRENCE_GAINS | HEX_CAP_VOICE_IDENTITIES | HEX_CAP_INSTRUMENT_RESET |
            (ANALYTIC ? 0 :
             HEX_CAP_PARAMETER_EVENTS | HEX_CAP_TYPED_PARAMETERS | HEX_CAP_CHANNEL_EXPRESSION),
        .parameter_count = synth_count(&source_id), .type_id_len = sizeof(type_id)-1,
        .tail_frames = TAIL_FRAMES,
        .max_state_bytes = STATEFUL ? HEX_PACKAGE_ABI_MAX_STATE_BYTES : 0,
    };
    memcpy(d->type_id, type_id, sizeof(type_id));
    return HEX_ABI_OK;
}

static int32_t parameter(uint32_t i, HexAbiParameterDescriptor *d) {
    if (!d) return HEX_ABI_INVALID_ARG;
    *d = (HexAbiParameterDescriptor){.struct_size = sizeof(*d)};
    return synth_param(&source_id, i, d) ? HEX_ABI_OK : HEX_ABI_INVALID_ARG;
}

static int32_t create(uint32_t rate, void **out) {
    if (!out) return HEX_ABI_INVALID_ARG;
    Instance *s = calloc(1, sizeof(*s));
    if (!s) return HEX_ABI_ALLOCATION_FAILED;
    s->rate = rate;
    s->synth = synth_new(&source_id, rate, &s->hz);
    if (!s->synth) { free(s); return HEX_ABI_INVALID_ARG; }
    *out = s;
    return HEX_ABI_OK;
}

extern bool synth_tune_sine(Synth *, uint32_t, const double (*)[128]);
uint32_t hex_device_abi_v1_event_limit(const void *instance) {
    return instance ? synth_event_limit(((const Instance *)instance)->synth) : 0;
}
void hex_device_abi_v1_dense_notes(void *instance, const HexAbiDenseNotes *extra) {
    Instance *s = instance;
    if (!s || !extra) return;
    s->dense.id_count = extra->id_count;
    s->dense.gain_count = extra->gain_count;
    if (extra->id_count && extra->id_count <= 195)
        memcpy(s->ids + 64, extra->ids, extra->id_count * sizeof(extra->ids[0]));
    if (extra->gain_count && extra->gain_count <= 195)
        memcpy(s->dense.gains, extra->gains, extra->gain_count * sizeof(extra->gains[0]));
}
void hex_device_abi_v1_occurrence_gains(void *instance, const HexAbiGainBatch *batch, uint64_t offset) {
    Instance *s = instance;
    if (!s || !batch) return;
    s->gain_offset = offset;
    s->gains.automated = batch->automated;
    s->gains.count = batch->count;
    if (batch->count && batch->count <= 128)
        memcpy(s->gains.gains, batch->gains, batch->count * sizeof(batch->gains[0]));
}
void hex_device_abi_v1_note_identities(void *instance, const uint64_t (*ids)[64]) {
    if (instance && ids) memcpy(((Instance *)instance)->ids, ids, sizeof(*ids));
}
int32_t hex_device_abi_v1_voice_status(const void *instance, HexAbiVoiceStatus *out) {
    if (!instance || !out) return HEX_ABI_INVALID_ARG;
    *out = (HexAbiVoiceStatus){0};
    return synth_status(((const Instance *)instance)->synth, out) ? HEX_ABI_OK : HEX_ABI_INVALID_ARG;
}
int32_t hex_device_abi_v1_tuning(void *instance, const double *hz) {
    Instance *s = instance;
    if (!s || !hz) return HEX_ABI_INVALID_ARG;
    for (size_t i = 0; i < 128; ++i)
        if (!isfinite(hz[i]) || hz[i] <= 0.) return HEX_ABI_INVALID_ARG;
    if (!memcmp(s->hz, hz, sizeof(s->hz))) return HEX_ABI_OK;
    memcpy(s->hz, hz, sizeof(s->hz));
    if (ANALYTIC && !synth_tune_sine(s->synth, s->rate, &s->hz)) return HEX_ABI_INVALID_ARG;
    return HEX_ABI_OK;
}

static void destroy(void *instance) {
    Instance *s = instance;
    if (s) { synth_free(s->synth); free(s); }
}

/* Sampler and Wavetable setup is a little-endian state version and bounded authored
 * payload. PCM is supplied only through the separate resource call. */
#if STATEFUL
extern bool synth_restore(Synth *, const uint8_t (*)[HEX_PACKAGE_ABI_MAX_STATE_BYTES], uint32_t);
#endif
static int32_t set_state(void *s, const uint8_t *bytes, uint32_t len) {
#if STATEFUL
    Instance *inst = s;
    if (!inst || len > sizeof(inst->setup) || (len && !bytes)) return HEX_ABI_INVALID_ARG;
    if (len) memcpy(inst->setup, bytes, len);
    inst->setup_len = len;
    return HEX_ABI_OK;
#else
    (void)bytes;
    return s && !len ? HEX_ABI_OK : HEX_ABI_INVALID_ARG;
#endif
}
static int32_t get_state(const void *s, uint8_t *bytes, uint32_t capacity, uint32_t *len) {
    (void)bytes; (void)capacity;
    if (!s || !len) return HEX_ABI_INVALID_ARG;
#if STATEFUL
    const Instance *inst = s;
    if (capacity < inst->setup_len || (inst->setup_len && !bytes)) return HEX_ABI_INVALID_ARG;
    if (inst->setup_len) memcpy(bytes, inst->setup, inst->setup_len);
    *len = inst->setup_len;
#else
    *len = 0;
#endif
    return HEX_ABI_OK;
}

#if CLOCKED
extern bool synth_check_clock(const Synth *, const HexAbiInstrumentClock *);
int32_t hex_device_abi_v1_check_clock(const void *instance, const HexAbiInstrumentClock *clock) {
    const Instance *s = instance;
    if (!s || !clock || clock->frames > HEX_PACKAGE_ABI_MAX_FRAMES || clock->transport > 2)
        return HEX_ABI_INVALID_ARG;
    return synth_check_clock(s->synth, clock) ? HEX_ABI_OK : HEX_ABI_INVALID_ARG;
}
void hex_device_abi_v1_instrument_clock(void *instance, const HexAbiInstrumentClock *clock) {
    if (instance && clock) ((Instance *)instance)->clock = *clock;
}
#endif

static int32_t process_resources(void *instance, const HexAbiProcessContext *ctx, const float *input, float *output,
                       const HexAbiParamEvent *params, const HexAbiNoteEvent *notes,
                       const HexAbiResourceView *views, uint32_t count) {
    if (count > (MULTI ? 64 : 1) || (count && !views)) return HEX_ABI_INVALID_ARG;
    (void)input;
    Instance *s = instance;
    if (!s || !ctx || !output || !ctx->frames || ctx->frames > 512 ||
        ctx->param_event_count > (WIDE ? HEX_PACKAGE_ABI_WIDE_PARAMS : HEX_PACKAGE_ABI_MAX_PARAM_EVENTS) || ctx->note_event_count > 259 ||
        (ctx->flags != HEX_PROCESS_PREPARE_RESOURCES && s->dense.id_count != (ctx->note_event_count > 64 ? ctx->note_event_count - 64 : 0)) ||
        (ctx->param_event_count && !params) || (ctx->note_event_count && !notes)) return HEX_ABI_INVALID_ARG;
    if (ctx->param_event_count) memcpy(s->params, params, ctx->param_event_count * sizeof(*params));
    if (ctx->note_event_count) memcpy(s->notes, notes, ctx->note_event_count * sizeof(*notes));
    // Pass a fixed, initialized pointer array across the fixture boundary.
    const HexAbiResourceView *sources[64] = {0};
    for (uint32_t i = 0; i < count; ++i) sources[i] = &views[i];
    const HexAbiInstrumentClock *clock = NULL;
#if CLOCKED
    if (s->clock.frames == ctx->frames) clock = &s->clock;
#endif
    bool ok = synth_render(s->synth, &s->audio, ctx->frames, &s->params, ctx->param_event_count,
                      &s->notes, ctx->note_event_count, ctx->flags, &sources, count, &s->tail, &s->hz, clock, &s->ids, &s->gains, s->gain_offset, &s->dense);
#if CLOCKED
    s->clock.frames = 0;
#endif
    if (!ok) return HEX_ABI_INVALID_ARG;
    memcpy(output, s->audio, ctx->frames * sizeof(s->audio[0]));
    return HEX_ABI_OK;
}

static int32_t process(void *instance, const HexAbiProcessContext *ctx, const float *input, float *output,
                       const HexAbiParamEvent *params, const HexAbiNoteEvent *notes) {
    if (BORROWED) return HEX_ABI_INVALID_ARG;
    return process_resources(instance, ctx, input, output, params, notes, NULL, 0);
}

#if BORROWED
int32_t hex_device_abi_v1_resources_entry(uint32_t version, HexAbiResourceVtableV1 *out) {
    if (version != 1 || !out || out->struct_size != sizeof(*out)) return HEX_ABI_UNSUPPORTED_ABI;
    *out = (HexAbiResourceVtableV1){sizeof(*out), 1, process_resources};
    return HEX_ABI_OK;
}
#endif

int32_t hex_device_abi_v1_entry(uint32_t version, HexAbiVtableV1 *out) {
    if (version != 1 || !out || out->struct_size != sizeof(*out)) return HEX_ABI_UNSUPPORTED_ABI;
    *out = (HexAbiVtableV1){sizeof(*out), 1, describe, parameter, create, destroy, set_state, get_state, process};
    return HEX_ABI_OK;
}

#if PREPARE
extern Synth *synth_prepare(const uint8_t (*)[128], uint32_t, const float (*)[HEX_PACKAGE_ABI_WIDE_PARAMS], uint32_t, uint32_t *, const double (*)[128], const HexAbiPressureRoute *);
int32_t hex_device_abi_v1_prepare(void *instance, const float *values, uint32_t count, uint32_t *timing) {
    Instance *s = instance;
    if (!s || !values || count > HEX_PACKAGE_ABI_WIDE_PARAMS || !timing) return HEX_ABI_INVALID_ARG;
    if (RESOURCE_TAIL && !count) {
        timing[0] = 0;
        timing[1] = s->tail;
        return HEX_ABI_OK;
    }
    float bank[HEX_PACKAGE_ABI_WIDE_PARAMS] = {0};
    memcpy(bank, values, count * sizeof(*values));
    Synth *next = synth_prepare(&source_id, s->rate, &bank, count, &timing[1], &s->hz, &s->pressure);
    if (!next) return HEX_ABI_INVALID_ARG;
#if STATEFUL
    if (s->setup_len && !synth_restore(next, &s->setup, s->setup_len)) {
        synth_free(next);
        return HEX_ABI_INVALID_ARG;
    }
#endif
    synth_free(s->synth);
    s->synth = next;
    memcpy(s->initial, bank, sizeof(bank));
    s->tail = timing[1];
    timing[0] = 0;
    return HEX_ABI_OK;
}
#endif
