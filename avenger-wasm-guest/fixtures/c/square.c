#include "fixture_abi.h"


static _Alignas(16) unsigned char arena[1 << 20];
static Reply reply;
static int initialized;
void _initialize(void) { initialized = 1; }
void *av_alloc(uint32_t n) {
  return initialized && n <= sizeof(arena) ? arena : 0;
}
Reply *av_call(Request *request) {
  if (request->entry != 0 || request->op != 1 || request->argc != 1) return 0;
  ArrowArray *x = request->inputs[0];
  double *v = x->buffers[1];
  // The host already cleared null payloads. Reuse its private input copy.
  for (uint32_t i = 0; i < request->rows; i++) v[i] *= v[i];
  reply.tag = 1;
  reply.count = request->rows;
  reply.payload = x;
  return &reply;
}
