/* A complete parameter-only MIDI package. Scale note velocity, retaining
 * occurrence IDs for overlapping notes and deterministic stop/seek flush. */
#include "hex_device_abi_v1.h"
#include <math.h>
#include <stdlib.h>
#include <string.h>

#define TYPE_ID "example.velocity"
#define VOICES 16u
typedef struct {
    uint64_t ids[VOICES];
    uint32_t count;
    float scale;
} Velocity;

static int32_t describe(HexAbiDescriptor *d) {
    *d = (HexAbiDescriptor){
        .struct_size = sizeof(*d), .magic = HEX_PACKAGE_ABI_MAGIC,
        .abi_version = 1, .device_kind = HEX_DEVICE_KIND_MIDI_PROCESSOR,
        .state_version = 1, .ui_version = 1, .package_major = 1,
        .capabilities = HEX_MIDI_CAPABILITIES, .type_id_len = sizeof(TYPE_ID)-1,
        .type_id = TYPE_ID, .parameter_count = 1
    };
    return HEX_ABI_OK;
}
static int32_t parameter(uint32_t index, HexAbiParameterDescriptor *d) {
    if (index) return HEX_ABI_INVALID_ARG;
    *d = (HexAbiParameterDescriptor){.struct_size = sizeof(*d), .id = 1,
        .min = 0, .max = 2, .default_value = 1, .name_len = 5, .name = "scale"};
    return HEX_ABI_OK;
}
static int32_t create(uint32_t rate, void **p) {
    (void)rate;
    *p = calloc(1, sizeof(Velocity));
    return *p ? HEX_ABI_OK : HEX_ABI_ALLOCATION_FAILED;
}
static int32_t set(void *p, const uint8_t *b, uint32_t n) {
    (void)p; (void)b; return n ? HEX_ABI_INVALID_ARG : HEX_ABI_OK;
}
static int32_t get(const void *p, uint8_t *b, uint32_t n, uint32_t *l) {
    (void)p; (void)b; (void)n; *l = 0; return HEX_ABI_OK;
}
static int32_t audio(void *p, const HexAbiProcessContext *c, const float *i, float *o,
                     const HexAbiParamEvent *a, const HexAbiNoteEvent *n) {
    (void)p; (void)c; (void)i; (void)o; (void)a; (void)n;
    return HEX_ABI_UNSUPPORTED_ABI;
}

int32_t hex_device_abi_v1_entry(uint32_t version, HexAbiVtableV1 *v) {
    if (version != 1 || !v || v->struct_size != sizeof(*v)) return HEX_ABI_UNSUPPORTED_ABI;
    *v = (HexAbiVtableV1){sizeof(*v), 1, describe, parameter, create, free, set, get, audio};
    return HEX_ABI_OK;
}

static int32_t update(Velocity *v, HexAbiMidiEvent *e, const void *context, HexMidiQueryFn query) {
    if (e->kind != HEX_MIDI_ON && e->kind != HEX_MIDI_OFF) return HEX_ABI_OK;
    uint32_t i = 0;
    while (i < v->count && v->ids[i] != e->occurrence_id) ++i;
    if (e->kind == HEX_MIDI_OFF) {
        if (i == v->count) return HEX_ABI_INVALID_STATE;
        v->ids[i] = v->ids[--v->count];
        return HEX_ABI_OK;
    }
    if (i != v->count || i == VOICES) return HEX_ABI_INVALID_STATE;
    float scale = v->scale;
    uint64_t word = query(context, 1, e->frame_offset);
    if (word) {
        uint32_t bits = (uint32_t)(word - 1);
        memcpy(&scale, &bits, sizeof(scale));
    }
    if (!isfinite(scale) || scale < 0 || scale > 2) return HEX_ABI_INVALID_ARG;
    int32_t velocity = (int32_t)(scale * e->value + 0.5f);
    e->value = velocity < 1 ? 1 : velocity > 127 ? 127 : velocity;
    v->ids[v->count++] = e->occurrence_id;
    return HEX_ABI_OK;
}

int32_t hex_device_abi_v1_midi(void *p, const void *source,
    const HexAbiMidiRequest *r, HexAbiMidiReply *reply, const HexAbiMidiEvent *in,
    HexAbiMidiEvent *out, const void *context, HexMidiQueryFn query) {
    Velocity *v = p;
    *reply = (HexAbiMidiReply){0};
    switch (r->op) {
    case HEX_MIDI_PREPARE:
        if (r->parameter_count != 1 || !isfinite(r->parameters[0]) ||
            r->parameters[0] < 0 || r->parameters[0] > 2) return HEX_ABI_INVALID_ARG;
        *v = (Velocity){.scale = r->parameters[0]};
        reply->runtime_version = 1;
        reply->twin_bytes = sizeof(*v);
        reply->max_input = reply->max_output = HEX_MIDI_MAX_EVENTS;
        reply->max_active = VOICES;
        reply->max_work = HEX_MIDI_MAX_EVENTS;
        return HEX_ABI_OK;
    case HEX_MIDI_STATUS:
        reply->active = v->count;
        reply->quiet = !v->count;
        return HEX_ABI_OK;
    case HEX_MIDI_CAN_COPY:
        reply->compatible = source != NULL;
        return HEX_ABI_OK;
    case HEX_MIDI_COPY: {
        float scale = v->scale;
        *v = *(const Velocity *)source;
        v->scale = scale;
        return HEX_ABI_OK;
    }
    case HEX_MIDI_RESET:
        v->count = 0;
        return HEX_ABI_OK;
    case HEX_MIDI_NARROW:
        reply->compatible = r->offset >= VOICES;
        return HEX_ABI_OK;
    case HEX_MIDI_PREFLIGHT_FLUSH:
    case HEX_MIDI_FLUSH:
        if (v->count > r->output_capacity) return HEX_ABI_INVALID_ARG;
        reply->work = reply->count = v->count;
        if (r->op == HEX_MIDI_FLUSH) {
            for (uint32_t i = 0; i < v->count; ++i) {
                out[i] = (HexAbiMidiEvent){.kind = HEX_MIDI_OFF,
                    .frame_offset = r->offset, .occurrence_id = v->ids[i]};
            }
            v->count = 0;
        }
        return HEX_ABI_OK;
    case HEX_MIDI_PREFLIGHT:
    case HEX_MIDI_PROCESS: {
        if (r->input_count > r->output_capacity) return HEX_ABI_INVALID_ARG;
        Velocity next = *v;
        for (uint32_t i = 0; i < r->input_count; ++i) {
            HexAbiMidiEvent e = in[i];
            int32_t status = update(&next, &e, context, query);
            if (status != HEX_ABI_OK) return status;
            if (r->op == HEX_MIDI_PROCESS) out[i] = e;
        }
        reply->work = reply->count = r->input_count;
        if (r->op == HEX_MIDI_PROCESS) *v = next;
        return HEX_ABI_OK;
    }
    default:
        return HEX_ABI_INVALID_ARG;
    }
}
