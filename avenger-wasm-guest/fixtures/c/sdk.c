#include <stdbool.h>
#include "avenger.h"

static av_reply *positive(const av_request *r) {
    const av_array *x = r->inputs[0];
    av_array *out = av_new_bool(r->rows);
    if (!out)
        return NULL;
    for (uint32_t i = 0; i < r->rows; ++i) {
        if (av_is_null(x, i)) {
            if (!av_set_null(out, i))
                return NULL;
        } else {
            av_set_bool(out, i, av_read_f64(x)[i] > 0);
        }
    }
    return av_result(out);
}

// Each group has one double as its entire state. Empty groups sum to zero.
static av_reply *sum_zero(const av_request *r) {
    av_array *out = av_new_f64(r->groups);
    if (!out)
        return NULL;
    double *sums = av_f64(out);
    for (uint32_t g = 0; g < r->groups; ++g) {
        if (r->op == AV_INITIALIZE)
            continue;
        bool merge = r->op == AV_MERGE;
        uint32_t start = merge ? r->ranges[g] : g;
        uint32_t end = merge ? r->ranges[g + 1] : g + 1;
        for (uint32_t i = start; i < end; ++i) {
            av_bytes state = av_state_at(r, i);
            double value;
            if (state.size != sizeof(value))
                return av_error("Invalid sum state");
            memcpy(&value, state.data, sizeof(value));
            sums[g] += value;
        }
        if (r->op == AV_UPDATE) {
            const av_array *x = r->inputs[0];
            for (uint32_t i = r->ranges[g]; i < r->ranges[g + 1]; ++i)
                if (!av_is_null(x, i))
                    sums[g] += av_read_f64(x)[i];
        }
    }
    if (r->op == AV_FINALIZE)
        return av_result(out);
    uint32_t *offsets = calloc(r->groups + 1, sizeof(*offsets));
    if (!offsets)
        return NULL;
    for (uint32_t g = 0; g < r->groups; ++g)
        offsets[g + 1] = (g + 1) * sizeof(double);
    return av_states(r->groups, offsets, sums);
}

static av_reply *lengths(const av_request *r) {
    const av_array *lists = r->inputs[0], *scale = r->inputs[1];
    if (av_is_null(scale, 0))
        return av_error("Expected a scale");
    av_array *out = av_new_struct(r->rows, 1);
    av_array *values = av_new_f64(r->rows);
    if (!out || !values)
        return NULL;
    out->children[0] = values;
    const uint32_t *offsets = av_offsets(lists);
    for (uint32_t i = 0; i < r->rows; ++i) {
        if (av_is_null(lists, i)) {
            if (!av_set_null(out, i) || !av_set_null(values, i))
                return NULL;
        } else {
            av_f64(values)[i] = (offsets[i + 1] - offsets[i]) * av_read_f64(scale)[0];
        }
    }
    return av_result(out);
}

static av_reply *zeros(const av_request *r) { return av_result(av_new_f64(r->rows)); }

#define FUNCTIONS(F)                                                                             \
    F("positive", positive, Scalar, "Boolean", AV_COLUMN("Float64")),                            \
        F("total", sum_zero, Aggregate, "Float64", AV_COLUMN("Float64")),                        \
        F("lengths", lengths, Window, AV_STRUCT(AV_FIELD("size", "Float64")),                    \
          AV_COLUMN(AV_LIST("String")), AV_CONSTANT("Float64")),                                 \
        F("zeros", zeros, Scalar, "Float64", AV_NO_INPUTS)
AV_MODULE(FUNCTIONS);
