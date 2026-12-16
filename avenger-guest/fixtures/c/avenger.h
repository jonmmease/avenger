// ABI 0. Compile for wasm32 only.
#pragma once
#include <stdint.h>
typedef struct ArrowArray {
  int64_t length, null_count, offset, n_buffers, n_children;
  void **buffers;
  struct ArrowArray **children;
  void *dictionary, *release, *private_data;
} ArrowArray;
typedef struct {
  uint32_t op, rows, groups, argc;
  ArrowArray **inputs;
  uint32_t *ranges, states, *offsets;
  uint8_t *bytes;
  uint32_t size, entry, reserved;
} Request;
typedef struct {
  uint32_t tag, count;
  void *payload;
  uint8_t *bytes;
  uint32_t size, reserved[3];
} Reply;
_Static_assert(sizeof(ArrowArray) == 64 && sizeof(Request) == 48 && sizeof(Reply) == 32, "expected wasm32");
