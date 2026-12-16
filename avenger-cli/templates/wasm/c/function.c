#include "avenger.h"

static av_reply *square(const av_request *r) {
    const av_array *x = r->inputs[0];
    av_array *out = av_new_f64(r->rows);
    if (!out) return NULL;
    for (uint32_t i = 0; i < r->rows; ++i) {
        if (av_is_null(x, i)) {
            if (!av_set_null(out, i)) return NULL;
        } else {
            double v = av_read_f64(x)[i];
            av_f64(out)[i] = v * v;
        }
    }
    return av_result(out);
}

AV_FUNCTION(square, Scalar, "Float64", AV_COLUMN("Float64"));
