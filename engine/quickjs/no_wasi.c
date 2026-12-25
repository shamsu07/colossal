// The C library asks an operating system for a few things through WASI, mostly in code that never
// runs. There is no such system here, and nothing that an agent sees may depend on one. So the module
// imports none of it, and asking fails.

#include <stdint.h>

#define NONE(name, ...)                                                                                \
    int32_t __imported_wasi_snapshot_preview1_##name(__VA_ARGS__) { __builtin_trap(); }

NONE(environ_get, int32_t values, int32_t text)
NONE(environ_sizes_get, int32_t count, int32_t size)
NONE(clock_time_get, int32_t clock, int64_t precision, int32_t time)
NONE(fd_close, int32_t file)
NONE(fd_fdstat_get, int32_t file, int32_t status)
NONE(fd_seek, int32_t file, int64_t offset, int32_t from, int32_t position)
NONE(fd_write, int32_t file, int32_t pieces, int32_t count, int32_t written)
NONE(poll_oneoff, int32_t waits, int32_t events, int32_t count, int32_t happened)
NONE(random_get, int32_t out, int32_t len)
_Noreturn void __imported_wasi_snapshot_preview1_proc_exit(int32_t code) { __builtin_trap(); }
