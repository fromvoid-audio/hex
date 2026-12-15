#include "hex_device_abi_v1.h"
#include <stdbool.h>
#include <stdlib.h>
#include <string.h>

/* This candidate deliberately has a new identity. The five-control fixture
   uses different IDs and must remain usable by its existing projects. */
static const char type_id[] = "hex.pkg.utility.full";
typedef struct Processor Processor;
extern Processor *utility_new(uint32_t rate);
extern void utility_free(Processor *processor);
extern bool utility_render(Processor *, const float (*)[14], float (*)[512][2], uint32_t, uint32_t);

typedef struct {
    Processor *processor;
    float values[14];
    float audio[512][2];
} Instance;

static const struct {
    const char *name;
    float min, max, initial;
    uint32_t flags;
} params[] = {
    {"gain", 0, 56.23413f, 1, HEX_PARAM_AMPLITUDE},
    {"balance", -1, 1, 0, 0},
    {"width", 0, 4, 1, HEX_PARAM_STEREO_ONLY},
    {"channel", 0, 3, 0, HEX_PARAM_CHANNEL_MODE},
    {"invert left", 0, 1, 0, HEX_PARAM_BOOLEAN},
    {"invert right", 0, 1, 0, HEX_PARAM_BOOLEAN},
    {"mono", 0, 1, 0, HEX_PARAM_BOOLEAN},
    {"mute", 0, 1, 0, HEX_PARAM_BOOLEAN},
    {"mid-side", 0, 1, 0, HEX_PARAM_BOOLEAN | HEX_PARAM_STEREO_ONLY},
    {"mid-side balance", -1, 1, 0, HEX_PARAM_STEREO_ONLY},
    {"dc remove", 0, 1, 0, HEX_PARAM_BOOLEAN},
    {"bass mono", 0, 1, 0, HEX_PARAM_BOOLEAN},
    {"bass mono cutoff", 50, 500, 200, HEX_PARAM_HZ},
    {"bass mono audition", 0, 1, 0, HEX_PARAM_BOOLEAN},
};

static int32_t describe(HexAbiDescriptor *d) {
    if (!d) return HEX_ABI_INVALID_ARG;
    *d = (HexAbiDescriptor){
        .struct_size = sizeof(*d), .magic = HEX_PACKAGE_ABI_MAGIC,
        .abi_version = 1, .device_kind = HEX_DEVICE_KIND_AUDIO_EFFECT,
        .state_version = 1, .ui_version = 1, .package_major = 1,
        .capabilities = HEX_CAP_AUDIO_EFFECT | HEX_CAP_PARAMETER_EVENTS |
            HEX_CAP_ZERO_LATENCY | HEX_CAP_TYPED_PARAMETERS | HEX_CAP_PROCESS_HISTORY,
        .parameter_count = 14, .type_id_len = sizeof(type_id)-1, .tail_frames = UINT32_MAX,
    };
    memcpy(d->type_id, type_id, sizeof(type_id));
    return HEX_ABI_OK;
}

static int32_t parameter(uint32_t i, HexAbiParameterDescriptor *d) {
    if (!d || i >= 14) return HEX_ABI_INVALID_ARG;
    *d = (HexAbiParameterDescriptor){
        .struct_size = sizeof(*d), .id = i+1, .min = params[i].min, .max = params[i].max,
        .default_value = params[i].initial, .flags = params[i].flags,
        .name_len = (uint32_t)strlen(params[i].name),
    };
    memcpy(d->name, params[i].name, d->name_len);
    return HEX_ABI_OK;
}

static int32_t create(uint32_t rate, void **out) {
    if (!out) return HEX_ABI_INVALID_ARG;
    Instance *s = calloc(1, sizeof(*s));
    if (!s) return HEX_ABI_INVALID_ARG;
    s->processor = utility_new(rate);
    if (!s->processor) { free(s); return HEX_ABI_INVALID_ARG; }
    for (unsigned i = 0; i < 14; ++i) s->values[i] = params[i].initial;
    *out = s;
    return HEX_ABI_OK;
}

static void destroy(void *instance) {
    Instance *s = instance;
    if (s) { utility_free(s->processor); free(s); }
}

/* All authored values use the host parameter table. */
static int32_t set_state(void *s, const uint8_t *bytes, uint32_t len) {
    (void)bytes;
    return s && !len ? HEX_ABI_OK : HEX_ABI_INVALID_ARG;
}
static int32_t get_state(const void *s, uint8_t *bytes, uint32_t capacity, uint32_t *len) {
    (void)bytes; (void)capacity;
    if (!s || !len) return HEX_ABI_INVALID_ARG;
    *len = 0;
    return HEX_ABI_OK;
}

static int32_t process(void *instance, const HexAbiProcessContext *ctx, const float *in,
                       float *out, const HexAbiParamEvent *events, const HexAbiNoteEvent *notes) {
    (void)notes;
    Instance *s = instance;
    if (!s || !ctx || !in || !out || ctx->frames > 512 || ctx->note_event_count ||
        ctx->param_event_count > HEX_PACKAGE_ABI_MAX_PARAM_EVENTS ||
        (ctx->param_event_count && !events)) return HEX_ABI_INVALID_ARG;
    uint32_t event = 0;
    for (uint32_t start = 0; start < ctx->frames;) {
        while (event < ctx->param_event_count && events[event].sample_offset == start) {
            uint32_t id = events[event].parameter_id;
            if (!id || id > 14) return HEX_ABI_INVALID_ARG;
            s->values[id-1] = events[event++].value;
        }
        uint32_t end = event < ctx->param_event_count ? events[event].sample_offset : ctx->frames;
        if (end <= start || end > ctx->frames) return HEX_ABI_INVALID_ARG;
        size_t bytes = (end-start) * sizeof(s->audio[0]);
        memcpy(s->audio, in + 2*start, bytes);
        if (!utility_render(s->processor, &s->values, &s->audio, end-start,
                            start ? 0 : ctx->flags)) return HEX_ABI_INVALID_ARG;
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

extern void utility_copy(Processor *, const Processor *);
extern uint32_t utility_quiet(const Processor *);

void hex_device_abi_v1_copy_history(void *destination, const void *source) {
    Instance *dst = destination;
    const Instance *src = source;
    memcpy(dst->values, src->values, sizeof(dst->values));
    utility_copy(dst->processor, src->processor);
}

uint32_t hex_device_abi_v1_is_quiet(const void *instance) {
    const Instance *s = instance;
    return utility_quiet(s->processor);
}
