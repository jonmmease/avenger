// Avenger ABI 0. Single-call guests for Clang wasm32, C11.
// Include anywhere. Declare AV_FUNCTION or AV_MODULE once after the handlers.
// Every allocation lives until this invocation's instance is discarded.
#ifndef AVENGER_H
#define AVENGER_H
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#if !defined(__wasm32__) || !defined(__clang__)
#error "avenger.h requires Clang targeting wasm32"
#endif

// Ordered Arrow descriptors. Input memory belongs to Avenger.
typedef struct av_array {
    uint64_t length, null_count, offset, n_buffers, n_children;
    void **buffers;
    struct av_array **children;
    uint32_t reserved[4];
} av_array;

enum { AV_SCALAR = 1, AV_PARTITION, AV_INITIALIZE, AV_UPDATE, AV_MERGE, AV_FINALIZE };
typedef struct {
    uint32_t op, rows, groups, input_count;
    const av_array *const *inputs;
    const uint32_t *ranges;
    uint32_t states;
    const uint32_t *state_offsets;
    const uint8_t *state_data;
    uint32_t data_bytes, entry, reserved;
} av_request;

typedef struct {
    uint32_t tag, count;
    const void *pointer;
    union {
        const void *data;
        uint32_t message_length;
    };
    uint32_t data_bytes, reserved[3];
} av_reply;

enum { AV_ARRAY = 1, AV_STATES, AV_ERROR };
enum { AV_FRAME_LIMIT = 64 << 20, AV_STATE_LIMIT = 1 << 20, AV_MESSAGE_LIMIT = 4096 };
_Static_assert(sizeof(void *) == 4 && sizeof(av_request) == 48 &&
                   offsetof(av_request, entry) == 40 && sizeof(av_reply) == 32 &&
                   offsetof(av_reply, data_bytes) == 16 && sizeof(av_array) == 64 &&
                   _Alignof(av_array) == 8 && offsetof(av_array, buffers) == 40 &&
                   offsetof(av_array, children) == 44,
               "Avenger ABI 0 requires wasm32");

// AV_FUNCTION(square, Scalar, "Float64", AV_COLUMN("Float64"));
// Type names are ABI strings. Use AV_LIST or AV_STRUCT to nest them.
// clang-format off
#define AV_LIST(T) {"Array":T}
#define AV_FIELD(name, T) [name,T]
#define AV_STRUCT(...) {"Struct":[__VA_ARGS__]}
// Capture JSON booleans before stdbool.h can expand them. Each input
// contributes two .ascii operands (a comma and a parameter). Drop the first comma.
#define AV_STR_RAW_(...) #__VA_ARGS__
#define AV_STR_(...) AV_STR_RAW_(__VA_ARGS__)
#define AV_COLUMN(T) ",", AV_STR_RAW_({"ty":T,"constant":false})
#define AV_CONSTANT(T) ",", AV_STR_RAW_({"ty":T,"constant":true})
#define AV_SKIP_COMMA_(first, ...) __VA_ARGS__
#define AV_NO_INPUTS ",", ""
#define AV_PREFIX_(kind) AV_STR_(AV_STR_({"name":"default","kind":kind,"inputs":[)) ","
#define AV_PARAMS_(...) AV_STR_(AV_SKIP_COMMA_(__VA_ARGS__)) ","
#define AV_OUTPUT_(...) AV_STR_(AV_STR_(],"output":__VA_ARGS__}))
#define AV_JSON_(name,fn,kind,out,...) ",", AV_STR_({"name":name,"kind":#kind,"inputs":[), AV_SKIP_COMMA_(__VA_ARGS__), AV_STR_(],"output":out})
#define AV_HANDLER_(name,fn,...) fn
#define AV_DROP_(...) AV_SKIP_COMMA_(__VA_ARGS__)
#define AV_IMPL_(meta,...) \
    __asm__(".section \".custom_section.avenger:function\",\"\",@\n.ascii " \
        AV_STR_(AV_STR_({"abi":0,"functions":[)) "," meta "," \
        AV_STR_(AV_STR_(],"lifetime":"single_call"})) "\n"); \
    __attribute__((export_name("av_alloc"))) void *av_alloc(uint32_t n) { \
        return n < sizeof(av_request) || n > AV_FRAME_LIMIT ? NULL : aligned_alloc(16, (n+15u)&~15u); \
    } \
    __attribute__((export_name("av_call"))) av_reply *av_call(const av_request *r) { \
        static av_reply *(*const handlers[])(const av_request *) = { __VA_ARGS__ }; \
        if (!r || r->entry >= sizeof(handlers)/sizeof(handlers[0])) return NULL; \
        return handlers[r->entry](r); \
    } \
    typedef int av_module_semicolon_
#define AV_MODULE(F) AV_IMPL_(AV_STR_(AV_DROP_(F(AV_JSON_))),F(AV_HANDLER_))
#define AV_FUNCTION(fn,kind,out,...) AV_IMPL_(AV_PREFIX_(#kind) AV_PARAMS_(__VA_ARGS__) AV_OUTPUT_(out),fn)
// clang-format on
// Inputs are borrowed. Check validity before reading a value or child range.
static inline int av_bit_(const uint8_t *bits, uint32_t i) {
    return (bits[i / 8] >> (i % 8)) & 1;
}
static inline int av_is_null(const av_array *a, uint32_t i) {
    return a->buffers[0] && !av_bit_(a->buffers[0], i);
}
static inline int av_read_bool(const av_array *a, uint32_t i) {
    return av_bit_(a->buffers[1], i);
}
static inline const int64_t *av_read_i64(const av_array *a) { return a->buffers[1]; }
static inline const int32_t *av_read_i32(const av_array *a) { return a->buffers[1]; }
static inline const double *av_read_f64(const av_array *a) { return a->buffers[1]; }
static inline const uint32_t *av_offsets(const av_array *a) { return a->buffers[1]; }
static inline const av_array *av_child(const av_array *a, uint32_t i) { return a->children[i]; }

typedef struct {
    const uint8_t *data;
    uint32_t size;
} av_bytes;
static inline av_bytes av_span_(const uint8_t *data, const uint32_t *offsets, uint32_t i) {
    uint32_t size = offsets[i + 1] - offsets[i];
    return (av_bytes){size ? data + offsets[i] : NULL, size};
}
// String and Bytes share the same layout. Strings do not have a trailing NUL.
static inline av_bytes av_bytes_at(const av_array *a, uint32_t i) {
    return av_span_(a->buffers[2], av_offsets(a), i);
}
static inline av_bytes av_state_at(const av_request *r, uint32_t i) {
    return av_span_(r->state_data, r->state_offsets, i);
}

// The host reads absolute pointers. A zero-length span has address zero.
static inline av_array *av_new_array(uint32_t rows, uint32_t buffers, uint32_t children) {
    if (!buffers || buffers > 3 || children > 1024)
        return NULL;
    av_array *a = calloc(1, sizeof(*a));
    if (!a)
        return NULL;
    a->length = rows;
    a->n_buffers = buffers;
    a->n_children = children;
    a->buffers = calloc(buffers, sizeof(void *));
    if (children)
        a->children = calloc(children, sizeof(av_array *));
    return a->buffers && (!children || a->children) ? a : NULL;
}
static inline av_array *av_new_struct(uint32_t rows, uint32_t fields) {
    return av_new_array(rows, 1, fields);
}
// Byte-width primitives only. Align decimal values even on a 32-bit target.
static inline av_array *av_new_fixed(uint32_t rows, uint32_t width) {
    if (!width || rows > AV_FRAME_LIMIT / width)
        return NULL;
    av_array *a = av_new_array(rows, 2, 0);
    if (a && rows) {
        uint32_t n = rows * width;
        a->buffers[1] = aligned_alloc(16, (n + 15u) & ~15u);
        if (!a->buffers[1])
            return NULL;
        memset(a->buffers[1], 0, n);
    }
    return a;
}
static inline av_array *av_new_f64(uint32_t rows) { return av_new_fixed(rows, sizeof(double)); }
static inline double *av_f64(av_array *a) { return a->buffers[1]; }
static inline uint32_t av_bitmap_size_(uint32_t n) { return n / 8 + (n % 8 != 0); }
static inline av_array *av_new_bool(uint32_t rows) {
    av_array *a = av_new_array(rows, 2, 0);
    uint32_t n = av_bitmap_size_(rows);
    if (a && n && (n > AV_FRAME_LIMIT || !(a->buffers[1] = calloc(n, 1))))
        return NULL;
    return a;
}
static inline void av_set_bool(av_array *a, uint32_t i, int value) {
    uint8_t *bits = a->buffers[1];
    uint8_t mask = 1u << (i % 8);
    bits[i / 8] = value ? bits[i / 8] | mask : bits[i / 8] & ~mask;
}

// Call before writing a row. Null payloads and masked children must stay zero.
static inline int av_set_null(av_array *a, uint32_t i) {
    if (i >= a->length)
        return 0;
    uint8_t *bits = a->buffers[0];
    if (!bits) {
        uint32_t n = av_bitmap_size_(a->length);
        if (n > AV_FRAME_LIMIT || !(bits = malloc(n)))
            return 0;
        memset(bits, 255, n);
        if (a->length % 8)
            bits[n - 1] = (1u << (a->length % 8)) - 1;
        a->buffers[0] = bits;
    }
    if (av_bit_(bits, i)) {
        ++a->null_count;
        bits[i / 8] &= ~(1u << (i % 8));
    }
    return 1;
}

static inline av_reply *av_result(const av_array *array) {
    static av_reply r;
    if (!array || array->length > UINT32_MAX)
        return NULL;
    r = (av_reply){.tag = AV_ARRAY, .count = array->length, .pointer = array};
    return &r;
}
// Supply a NUL-terminated UTF-8 string. The reply owns a copy.
static inline av_reply *av_error(const char *message) {
    static av_reply r;
    if (!message || !*message)
        return NULL;
    size_t n = 0;
    while (n < AV_MESSAGE_LIMIT && message[n])
        ++n;
    while (n && ((unsigned char)message[n] & 0xc0) == 0x80)
        --n;
    if (!n)
        return NULL;
    char *copy = malloc(n);
    if (!copy)
        return NULL;
    memcpy(copy, message, n);
    r = (av_reply){.tag = AV_ERROR, .count = 1, .pointer = copy, .message_length = n};
    return &r;
}
// One byte span per group. Offsets and bytes must outlive the handler.
static inline av_reply *av_states(uint32_t groups, const uint32_t *offsets, const void *bytes) {
    static av_reply r;
    if (!offsets || offsets[0] || groups >= AV_FRAME_LIMIT / 4)
        return NULL;
    uint32_t n = offsets[groups];
    if ((n && !bytes) || n > AV_FRAME_LIMIT)
        return NULL;
    for (uint32_t i = 0; i < groups; ++i)
        if (offsets[i + 1] < offsets[i] || offsets[i + 1] - offsets[i] > AV_STATE_LIMIT)
            return NULL;
    r = (av_reply){.tag = AV_STATES,
                   .count = groups,
                   .pointer = offsets,
                   .data = n ? bytes : NULL,
                   .data_bytes = n};
    return &r;
}
#endif

/*
Copyright 2026 Jon Mease

Redistribution and use in source and binary forms, with or without modification, are
permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this list of
conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright notice, this list of
conditions and the following disclaimer in the documentation and/or other materials
provided with the distribution.

3. Neither the name of the copyright holder nor the names of its contributors may be used
to endorse or promote products derived from this software without specific prior written
permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS
OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF
MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE
COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL,
EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF
SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION)
HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR
TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
*/
