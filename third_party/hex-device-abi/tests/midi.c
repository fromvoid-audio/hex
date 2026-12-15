#include "hex_device_abi_v1.h"
#include <stdlib.h>

_Static_assert(sizeof(HexAbiMidiRequest) == 280, "request layout");
_Static_assert(sizeof(HexAbiMidiReply) == 48, "reply layout");
_Static_assert(sizeof(HexAbiMidiEvent) == 24, "event layout");

static int32_t describe(HexAbiDescriptor *d) {
    *d = (HexAbiDescriptor){
        .struct_size = sizeof(*d), .magic = HEX_PACKAGE_ABI_MAGIC,
        .abi_version = 1, .device_kind = HEX_DEVICE_KIND_MIDI_PROCESSOR,
        .state_version = 1, .ui_version = 1, .package_major = 1,
        .capabilities = HEX_MIDI_CAPABILITIES, .type_id_len = 8, .type_id = "test.mid"
    };
    return HEX_ABI_OK;
}
static int32_t param(uint32_t i, HexAbiParameterDescriptor *d) { return HEX_ABI_INVALID_ARG; }
static int32_t create(uint32_t rate, void **p) {
    *p = calloc(1, sizeof(uint32_t));
    return *p ? HEX_ABI_OK : HEX_ABI_ALLOCATION_FAILED;
}
static int32_t set(void *p, const uint8_t *b, uint32_t n) { return HEX_ABI_INVALID_ARG; }
static int32_t get(const void *p, uint8_t *b, uint32_t n, uint32_t *l) { return HEX_ABI_INVALID_ARG; }
static int32_t audio(void *p, const HexAbiProcessContext *c, const float *i, float *o,
                     const HexAbiParamEvent *a, const HexAbiNoteEvent *n) { return HEX_ABI_INVALID_ARG; }

int32_t hex_device_abi_v1_entry(uint32_t version, HexAbiVtableV1 *v) {
    *v = (HexAbiVtableV1){sizeof(*v), 1, describe, param, create, free, set, get, audio};
    return HEX_ABI_OK;
}

#ifndef OMIT_ENTRY
int32_t hex_device_abi_v1_midi(void *p, const void *source,
    const HexAbiMidiRequest *r, HexAbiMidiReply *reply, const HexAbiMidiEvent *in,
    HexAbiMidiEvent *out, const void *context, HexMidiQueryFn query) {
    if (r->op == HEX_MIDI_CAN_COPY) {
        reply->compatible = source != NULL;
        return HEX_ABI_OK;
    }
    if (r->op != HEX_MIDI_PROCESS || r->input_count != 1 ||
        query(context, 0, r->frames) != 123 || query(context, 4, 1) != 0x3f800001 ||
        query(context, 4, r->frames) != 0) return HEX_ABI_INVALID_ARG;
    reply->count = 1;
    if (r->output_capacity) out[0] = in[0];
    return HEX_ABI_OK;
}
#endif
