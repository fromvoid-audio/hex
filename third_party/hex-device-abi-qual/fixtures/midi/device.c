/* One independently linked processor per module. Copy only the caller's
 * declared slices into fixed storage before passing array references to Rust. */
#include <stdbool.h>
#include "hex_device_abi_v1.h"
#include <stdlib.h>
#include <string.h>

typedef struct Module Module;
typedef HexAbiMidiEvent Events[HEX_MIDI_MAX_EVENTS];
typedef struct {
    Module *inner;
    Events input, output;
} Instance;
static const uint8_t source_id[128] = SOURCE_ID;
extern uint32_t midi_count(const uint8_t (*)[128]);
extern bool midi_parameter(const uint8_t (*)[128], uint32_t, HexAbiParameterDescriptor *);
extern Module *midi_new(const uint8_t (*)[128], uint32_t);
extern void midi_free(Module *);
extern bool midi_dispatch(Module *, const Module *, const HexAbiMidiRequest *, HexAbiMidiReply *,
                          const Events *, Events *, const void *, HexMidiQueryFn);

static int32_t describe(HexAbiDescriptor *d) {
    *d = (HexAbiDescriptor){
        .struct_size = sizeof(*d), .magic = HEX_PACKAGE_ABI_MAGIC,
        .abi_version = 1, .device_kind = HEX_DEVICE_KIND_MIDI_PROCESSOR,
        .state_version = 1, .ui_version = 1, .package_major = 1,
        .capabilities = HEX_MIDI_CAPABILITIES, .type_id_len = sizeof(TYPE_ID)-1,
        .type_id = TYPE_ID, .parameter_count = midi_count(&source_id)
    };
    return HEX_ABI_OK;
}
static int32_t parameter(uint32_t index, HexAbiParameterDescriptor *d) {
    *d = (HexAbiParameterDescriptor){.struct_size = sizeof(*d)};
    return midi_parameter(&source_id, index, d) ? HEX_ABI_OK : HEX_ABI_INVALID_ARG;
}
static int32_t create(uint32_t rate, void **p) {
    Instance *s = calloc(1, sizeof(*s));
    if (!s) return HEX_ABI_ALLOCATION_FAILED;
    s->inner = midi_new(&source_id, rate);
    if (!s->inner) {
        free(s);
        return HEX_ABI_INVALID_STATE;
    }
    *p = s;
    return HEX_ABI_OK;
}
static void destroy(void *p) {
    Instance *s = p;
    midi_free(s->inner);
    free(s);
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
    *v = (HexAbiVtableV1){sizeof(*v), 1, describe, parameter, create, destroy, set, get, audio};
    return HEX_ABI_OK;
}

int32_t hex_device_abi_v1_midi(void *p, const void *source,
    const HexAbiMidiRequest *r, HexAbiMidiReply *reply, const HexAbiMidiEvent *in,
    HexAbiMidiEvent *out, const void *context, HexMidiQueryFn query) {
    Instance *s = p;
    const Instance *prev = source;
    if (!s || s == prev || !r || !reply || !query ||
        r->input_count > HEX_MIDI_MAX_EVENTS || r->output_capacity > HEX_MIDI_MAX_EVENTS ||
        (r->input_count && !in)) return HEX_ABI_INVALID_ARG;
    if (r->input_count) memcpy(s->input, in, r->input_count * sizeof(*in));
    *reply = (HexAbiMidiReply){0};
    if (!midi_dispatch(s->inner, prev ? prev->inner : NULL, r, reply,
                       &s->input, &s->output, context, query)) return HEX_ABI_INVALID_STATE;
    if (r->op == HEX_MIDI_PREPARE) {
        if (reply->twin_bytes > UINT32_MAX - sizeof(*s)) return HEX_ABI_INVALID_STATE;
        reply->twin_bytes += sizeof(*s);
    }
    if (reply->count > r->output_capacity) return HEX_ABI_INVALID_STATE;
    if ((r->op == HEX_MIDI_PROCESS || r->op == HEX_MIDI_FLUSH) && reply->count) {
        if (!out) return HEX_ABI_INVALID_ARG;
        memcpy(out, s->output, reply->count * sizeof(*out));
    }
    return HEX_ABI_OK;
}
