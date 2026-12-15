#include "hex_device_abi_v1.h"
#include <stdbool.h>
#include <stdlib.h>
#include <string.h>

/* The offline builder defines SOURCE_ID, PACKAGE_ID and LATENCY. */
static const uint8_t source_id[128] = SOURCE_ID;
static const char type_id[] = PACKAGE_ID;
typedef struct Processor Processor;
extern uint32_t effect_count(const uint8_t (*)[128]);
extern bool effect_param(const uint8_t (*)[128], uint32_t, HexAbiParameterDescriptor *);
extern Processor *effect_new(const uint8_t (*)[128], uint32_t, const float (*)[HEX_PACKAGE_ABI_WIDE_PARAMS], uint32_t *);
extern void effect_free(Processor *processor);
extern bool effect_render(Processor *, const float (*)[HEX_PACKAGE_ABI_WIDE_PARAMS], float (*)[512][2], const float (*)[512][2], uint32_t, uint32_t, const HexAbiClockFrame (*)[512], uint32_t);
extern void effect_finish(Processor *, uint32_t);
typedef struct {
    Processor *processor;
#if NODE_STATE
    uint8_t state[HEX_PACKAGE_ABI_MAX_STATE_BYTES];
    uint32_t state_len;
#endif
    uint32_t count;
    uint32_t ids[HEX_PACKAGE_ABI_WIDE_PARAMS];
    uint32_t setup_id;
    float values[HEX_PACKAGE_ABI_WIDE_PARAMS];
    float audio[512][2];
    float key[512][2];
    uint32_t rate;
    HexAbiClockFrame clock[512];
    uint32_t clock_count;
} Instance;

static int32_t describe(HexAbiDescriptor *d) {
    if (!d) return HEX_ABI_INVALID_ARG;
    *d = (HexAbiDescriptor){
        .struct_size = sizeof(*d), .magic = HEX_PACKAGE_ABI_MAGIC,
        .abi_version = 1, .device_kind = HEX_DEVICE_KIND_AUDIO_EFFECT,
        .state_version = 1, .ui_version = 1, .package_major = 1,
#if NODE_STATE
        .package_patch = 1, .max_state_bytes = HEX_PACKAGE_ABI_MAX_STATE_BYTES,
#endif
        .capabilities = (NODE_STATE ? HEX_CAP_STATE_PERSISTENCE : 0) | (WIDE ? HEX_CAP_WIDE_PARAMETERS : 0) | HEX_CAP_AUDIO_EFFECT | HEX_CAP_PARAMETER_EVENTS |
            (PREPARE ? HEX_CAP_EFFECT_PREPARE : (LATENCY ? 0 : HEX_CAP_ZERO_LATENCY)) |
            (KEYED ? HEX_CAP_STEREO_SIDECHAIN : 0) | HEX_CAP_TYPED_PARAMETERS |
            (AUDITION ? HEX_CAP_AUDITION : 0) |
            (METER ? HEX_CAP_DYNAMICS_METER : 0) |
            HEX_CAP_PROCESS_HISTORY | HEX_CAP_FINISH_BLOCK | (USE_CLOCK ? HEX_CAP_EFFECT_CLOCK : 0),
        .reported_latency_frames = LATENCY,
        .parameter_count = effect_count(&source_id), .type_id_len = sizeof(type_id)-1, .tail_frames = UINT32_MAX,
    };
    memcpy(d->type_id, type_id, sizeof(type_id));
    return HEX_ABI_OK;
}

static int32_t parameter(uint32_t i, HexAbiParameterDescriptor *d) {
    if (!d) return HEX_ABI_INVALID_ARG;
    *d = (HexAbiParameterDescriptor){.struct_size = sizeof(*d)};
    return effect_param(&source_id, i, d) ? HEX_ABI_OK : HEX_ABI_INVALID_ARG;
}

static int32_t create(uint32_t rate, void **out) {
    if (!out) return HEX_ABI_INVALID_ARG;
    Instance *s = calloc(1, sizeof(*s));
    if (!s) return HEX_ABI_INVALID_ARG;
    s->rate = rate;
    s->count = effect_count(&source_id);
    if (s->count > HEX_PACKAGE_ABI_WIDE_PARAMS) { free(s); return HEX_ABI_INVALID_ARG; }
    for (unsigned i = 0; i < s->count; ++i) {
        HexAbiParameterDescriptor param;
        if (parameter(i, &param) != HEX_ABI_OK) {
            free(s); return HEX_ABI_INVALID_ARG;
        }
        if (param.flags & HEX_PARAM_SETUP) s->setup_id = param.id;
        s->ids[i] = param.id;
        s->values[i] = param.default_value;
    }
    uint32_t latency = 0;
    s->processor = effect_new(&source_id, rate, &s->values, &latency);
    if (!s->processor) { free(s); return HEX_ABI_INVALID_ARG; }
    if (!PREPARE && latency != LATENCY) {
        effect_free(s->processor); free(s); return HEX_ABI_INVALID_ARG;
    }
    *out = s;
    return HEX_ABI_OK;
}

static void destroy(void *instance) {
    Instance *s = instance;
    if (s) { effect_free(s->processor); free(s); }
}

#if NODE_STATE
extern Processor *effect_restore_eq(uint32_t, const uint8_t (*)[HEX_PACKAGE_ABI_MAX_STATE_BYTES],
    uint32_t, uint32_t (*)[HEX_PACKAGE_ABI_WIDE_PARAMS], float (*)[HEX_PACKAGE_ABI_WIDE_PARAMS], uint32_t *);
#endif
static int32_t set_state(void *s, const uint8_t *bytes, uint32_t len) {
#if NODE_STATE
    Instance *inst = s;
    if (!inst || len > sizeof(inst->state) || (len && !bytes)) return HEX_ABI_INVALID_ARG;
    uint8_t state[HEX_PACKAGE_ABI_MAX_STATE_BYTES] = {0};
    if (len) memcpy(state, bytes, len);
    Processor *next = effect_restore_eq(inst->rate, &state, len, &inst->ids, &inst->values, &inst->count);
    if (!next) return HEX_ABI_INVALID_ARG;
    effect_free(inst->processor);
    inst->processor = next;
    memcpy(inst->state, state, len);
    inst->state_len = len;
    return HEX_ABI_OK;
#else
    (void)bytes;
    return s && !len ? HEX_ABI_OK : HEX_ABI_INVALID_ARG;
#endif
}
static int32_t get_state(const void *s, uint8_t *bytes, uint32_t capacity, uint32_t *len) {
    (void)bytes; (void)capacity;
    if (!s || !len) return HEX_ABI_INVALID_ARG;
#if NODE_STATE
    const Instance *inst = s;
    if (capacity < inst->state_len || (inst->state_len && !bytes)) return HEX_ABI_INVALID_ARG;
    if (inst->state_len) memcpy(bytes, inst->state, inst->state_len);
    *len = inst->state_len;
#else
    *len = 0;
#endif
    return HEX_ABI_OK;
}

static int32_t process(void *instance, const HexAbiProcessContext *ctx, const float *in,
                       float *out, const HexAbiParamEvent *events, const HexAbiNoteEvent *notes) {
    (void)notes;
    Instance *s = instance;
    if (!s || !ctx || !in || !out || ctx->frames > 512 || ctx->note_event_count ||
        ctx->param_event_count > (WIDE ? HEX_PACKAGE_ABI_WIDE_PARAMS : HEX_PACKAGE_ABI_MAX_PARAM_EVENTS) ||
        (ctx->param_event_count && !events)) return HEX_ABI_INVALID_ARG;
    const float *key = NULL;
    if (KEYED) {
        if (ctx->struct_size != sizeof(HexAbiSidechainContext)) return HEX_ABI_SIZE_MISMATCH;
        key = ((const HexAbiSidechainContext *)ctx)->key_stereo;
    }
    uint32_t event = 0;
    for (uint32_t start = 0; start < ctx->frames;) {
        while (event < ctx->param_event_count && events[event].sample_offset == start) {
            uint32_t id = events[event].parameter_id;
            if (id == s->setup_id) return HEX_ABI_INVALID_ARG;
            unsigned i = 0;
            while (i < s->count && s->ids[i] != id) ++i;
            if (i == s->count) return HEX_ABI_INVALID_ARG;
            s->values[i] = events[event++].value;
        }
        uint32_t end = event < ctx->param_event_count ? events[event].sample_offset : ctx->frames;
        if (end <= start || end > ctx->frames) return HEX_ABI_INVALID_ARG;
        size_t bytes = (end-start) * sizeof(s->audio[0]);
        memcpy(s->audio, in + 2*start, bytes);
        if (key) memcpy(s->key, key + 2*start, bytes);
        if (!effect_render(s->processor, &s->values, &s->audio, key ? &s->key : NULL, end-start,
                            start ? 0 : ctx->flags, &s->clock, s->clock_count == ctx->frames ? start : 512)) return HEX_ABI_INVALID_ARG;
        memcpy(out + 2*start, s->audio, bytes);
        start = end;
    }
    return event == ctx->param_event_count ? HEX_ABI_OK : HEX_ABI_INVALID_ARG;
}

int32_t hex_device_abi_v1_entry(uint32_t version, HexAbiVtableV1 *out) {
    if (version != 1 || !out || out->struct_size != sizeof(*out)) return HEX_ABI_UNSUPPORTED_ABI;
    *out = (HexAbiVtableV1){sizeof(*out), 1, describe, parameter, create, destroy, set_state, get_state, process};
    return HEX_ABI_OK;
}

extern void effect_copy(Processor *, const Processor *);
extern uint32_t effect_quiet(const Processor *);

void hex_device_abi_v1_copy_history(void *destination, const void *source) {
    Instance *dst = destination;
    const Instance *src = source;
    memcpy(dst->values, src->values, sizeof(dst->values));
    effect_copy(dst->processor, src->processor);
}

uint32_t hex_device_abi_v1_is_quiet(const void *instance) {
    const Instance *s = instance;
    return effect_quiet(s->processor);
}

void hex_device_abi_v1_finish_block(void *instance, uint32_t commit) {
    effect_finish(((Instance *)instance)->processor, commit);
}

#if AUDITION
extern uint64_t effect_audition(Processor *, uint32_t, uint32_t, uint8_t);
uint64_t hex_device_abi_v1_audition(void *instance, uint32_t op, uint32_t index, uint8_t lane) {
    if (!instance) return 0;
    return effect_audition(((Instance *)instance)->processor, op, index, lane);
}
#endif

#if METER
extern uint32_t effect_meter(Processor *, HexAbiDynamicsMeter *);
uint32_t hex_device_abi_v1_take_dynamics_meter(void *instance, HexAbiDynamicsMeter *out) {
    if (!instance || !out) return 0;
    return effect_meter(((Instance *)instance)->processor, out);
}
#endif

void hex_device_abi_v1_clock(void *instance, const HexAbiClockFrame *clock, uint32_t count) {
    Instance *s = instance;
    s->clock_count = count <= 512 ? count : 0;
    if (s->clock_count) memcpy(s->clock, clock, count * sizeof(*clock));
}

int32_t hex_device_abi_v1_prepare(void *instance, const float *values, uint32_t count,
                                  uint32_t *latency) {
    Instance *s = instance;
    if (!PREPARE || !s || !values || count != s->count || !latency) return HEX_ABI_INVALID_ARG;
    float base[HEX_PACKAGE_ABI_WIDE_PARAMS] = {0};
    memcpy(base, values, count * sizeof(*values));
    Processor *prepared = effect_new(&source_id, s->rate, &base, latency);
    if (!prepared) return HEX_ABI_INVALID_ARG;
    effect_free(s->processor);
    s->processor = prepared;
    memcpy(s->values, base, sizeof(base));
    return HEX_ABI_OK;
}
