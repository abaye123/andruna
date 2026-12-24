/*
 * Andruna's gralloc host API (ADR 0062, ADR 0072).
 *
 * Graphic buffers are Direct3D 11 textures on ANGLE's device, or memory for
 * the formats that have no texture (ADR 0278), kept in a table of the host
 * (crates/andruna-gles/src/buffer.rs). Guest code reaches
 * it through libandruna_gralloc.so, a stub library whose functions jump to
 * the host's. Only libui's back end (AndrunaGralloc.cpp) calls them.
 *
 * Status values are 0 or a negative errno, which are libui's status_t
 * values (BAD_VALUE is -EINVAL, NO_MEMORY -ENOMEM, NO_INIT -ENODEV).
 */

#pragma once

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* The first int of a buffer handle ('ANDB'). */
#define ANDRUNA_GRALLOC_MAGIC 0x414E4442

/*
 * A buffer handle is a native_handle_t with no file descriptor and these
 * ints, so that it can be flattened, cloned and compared like any other.
 */
enum {
    ANDRUNA_GRALLOC_INT_MAGIC = 0,
    ANDRUNA_GRALLOC_INT_ID_LO,
    ANDRUNA_GRALLOC_INT_ID_HI,
    ANDRUNA_GRALLOC_INT_WIDTH,
    ANDRUNA_GRALLOC_INT_HEIGHT,
    ANDRUNA_GRALLOC_INT_FORMAT,
    ANDRUNA_GRALLOC_INT_USAGE_LO,
    ANDRUNA_GRALLOC_INT_USAGE_HI,
    ANDRUNA_GRALLOC_INT_STRIDE,
    ANDRUNA_GRALLOC_INT_LAYERS,
    ANDRUNA_GRALLOC_INT_BYTES,
    ANDRUNA_GRALLOC_HANDLE_INTS
};

/*
 * A usage bit of a consumer (GRALLOC_USAGE_PRIVATE_0): it shows its buffers
 * with the first row on top, whatever transform they are queued with, so
 * EGL gives it such buffers (ADR 0278).
 */
#define ANDRUNA_GRALLOC_USAGE_TOP_DOWN (UINT64_C(1) << 28)

struct andruna_gralloc_info {
    uint64_t id;
    uint32_t width;
    uint32_t height;
    uint32_t stride; /* in pixels; in bytes for RAW10 and RAW12 */
    int32_t format;  /* android.hardware.graphics.common.PixelFormat */
    uint64_t usage;  /* android.hardware.graphics.common.BufferUsage */
    uint32_t layers;
    uint32_t bytes; /* the size of the pixels with the padding */
};

#ifdef __cplusplus
static_assert(sizeof(struct andruna_gralloc_info) == 40, "host layout");
#else
_Static_assert(sizeof(struct andruna_gralloc_info) == 40, "host layout");
#endif

/* Allocates a buffer with one reference. */
int andruna_gralloc_allocate(uint32_t width, uint32_t height, int32_t format, uint64_t usage,
                             uint32_t layers, struct andruna_gralloc_info* out);
/* 0 when a buffer with this description can be allocated. */
int andruna_gralloc_check(uint32_t width, uint32_t height, int32_t format, uint64_t usage,
                          uint32_t layers);
/* Adds a reference (an imported handle). */
int andruna_gralloc_retain(uint64_t id);
/* Drops a reference; the last one frees the buffer. */
void andruna_gralloc_release(uint64_t id);
/*
 * Locks a rectangle (all of the buffer when it is empty) for CPU access;
 * *data is the buffer's first pixel, rows are `stride` pixels apart. Locks
 * that only read can overlap; -EBUSY for any other two.
 */
int andruna_gralloc_lock(uint64_t id, uint64_t usage, int32_t left, int32_t top, int32_t width,
                         int32_t height, void** data);
/* Ends the lock; written pixels reach the texture. */
int andruna_gralloc_unlock(uint64_t id);

#ifdef __cplusplus
}
#endif
