#include "fixture.h"

extern "C" bool exports_avenger_fixture_math_square(
    avenger_fixture_numbers_column_t *x, avenger_fixture_numbers_column_t *out, fixture_string_t *err) {
    try {
        for (size_t i = 0; i < x->len; ++i) {
            double &v = x->ptr[i];
            if (v < 0) throw i;
            v *= v;
        }
        *out = *x;
        return true;
    } catch (...) {
        avenger_fixture_numbers_column_free(x);
        fixture_string_dup(err, "negative input");
        return false;
    }
}

extern "C" bool exports_avenger_fixture_identity_same(
    avenger_fixture_numbers_column_t *x, avenger_fixture_numbers_column_t *out, fixture_string_t *) {
    *out = *x;
    return true;
}
