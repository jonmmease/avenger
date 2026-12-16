#include "avenger.h"

// Exercise guest-side invariants that are hard to observe through SQL.
static av_reply *check(const av_request *r) {
    (void)r;
    for (unsigned i = 0; i < 10; i++) {
        av_array *a = av_new_bool(i);
        if (!a || (!!i != !!a->buffers[1]))
            return NULL;
        if (!i)
            continue;
        av_set_bool(a, i - 1, 1);
        if (!av_read_bool(a, i - 1))
            return NULL;
        av_set_bool(a, i - 1, 0);
        if (!av_set_null(a, i - 1) || !av_set_null(a, i - 1) || a->null_count != 1 ||
            !av_is_null(a, i - 1) ||
            ((uint8_t *)a->buffers[0])[(i - 1) / 8] != (1u << ((i - 1) % 8)) - 1)
            return NULL;
    }
    for (uint32_t width = 16; width <= 32; width *= 2) {
        av_array *a = av_new_fixed(3, width);
        if (!a || ((uintptr_t)a->buffers[1] % 16))
            return NULL;
    }
    uint32_t offsets[] = {0, 0, 4};
    if (av_new_fixed(1, 0) || av_new_fixed(UINT32_MAX, 32) || av_states(2, offsets, NULL) ||
        av_error(NULL) || av_span_(NULL, offsets, 0).data)
        return NULL;
    char text[4100];
    memset(text, 'a', 4095);
    memcpy(text + 4095, "\xe2\x82\xac", 4);
    return av_error(text);
}
AV_FUNCTION(check, Scalar, "Float64", AV_NO_INPUTS);
