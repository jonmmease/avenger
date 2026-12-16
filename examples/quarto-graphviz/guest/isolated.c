// WASI SDK 29, wasi-libc ac020b86fd44. Match the lowered import signatures in
// libc-bottom-half/sources/__wasilibc_real.c. No files, clocks or host environment.
#include <stdint.h>
#include <wasi/api.h>

#define HOST(name) __imported_wasi_snapshot_preview1_##name
int32_t HOST(environ_get)(int32_t vector, int32_t buffer) { return 0; }
int32_t HOST(environ_sizes_get)(int32_t count, int32_t size) {
    *(uint32_t *)(uintptr_t)count = 0;
    *(uint32_t *)(uintptr_t)size = 0;
    return 0;
}
int32_t HOST(clock_time_get)(int32_t clock, int64_t precision, int32_t result) {
    *(uint64_t *)(uintptr_t)result = 0;
    return 0;
}
_Noreturn void HOST(proc_exit)(int32_t status) { __builtin_trap(); }

#define DENY(name, ...)                                                                          \
    int32_t HOST(name)(__VA_ARGS__) { return __WASI_ERRNO_BADF; }
DENY(fd_close, int32_t fd)
DENY(fd_fdstat_get, int32_t fd, int32_t stat)
DENY(fd_fdstat_set_flags, int32_t fd, int32_t flags)
DENY(fd_filestat_get, int32_t fd, int32_t stat)
DENY(fd_prestat_get, int32_t fd, int32_t stat)
DENY(fd_prestat_dir_name, int32_t fd, int32_t path, int32_t size)
DENY(fd_read, int32_t fd, int32_t iov, int32_t count, int32_t result)
DENY(fd_seek, int32_t fd, int64_t offset, int32_t whence, int32_t result)
DENY(fd_write, int32_t fd, int32_t iov, int32_t count, int32_t result)
DENY(path_filestat_get, int32_t fd, int32_t flags, int32_t path, int32_t size, int32_t result)
DENY(path_open, int32_t fd, int32_t flags, int32_t path, int32_t size, int32_t oflags,
     int64_t base, int64_t inheriting, int32_t fdflags, int32_t result)
