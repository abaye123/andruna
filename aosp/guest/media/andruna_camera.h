// Andruna: the host's camera interface for guest code (ADR 0151).
//
// The functions are implemented by andruna-media (crates/andruna-media,
// src/camera_host.rs) and bound by andruna-linker from its host table. They
// are declared weak, so a library that uses them links and loads without
// the host (a function the host does not provide is null): call
// andruna_camera_available() first.
//
// sysd captures from the PC's cameras with Media Foundation after the
// package's CAMERA check and sends the frames to the process; frames are
// NV12 (a luma plane of `width` bytes per row, then the interleaved Cb Cr
// plane at half the height), stamped with CLOCK_MONOTONIC.
//
// Errors are negative Linux errno values. Open cameras are named by
// handles.

#pragma once

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// andruna_camera_info.facing. A PC camera is offered as both a back and a
// front camera (the compatibility policy); a camera plugged into a PC that
// has a built-in one is external.
#define ANDRUNA_CAMERA_FACING_BACK 0u
#define ANDRUNA_CAMERA_FACING_FRONT 1u
#define ANDRUNA_CAMERA_FACING_EXTERNAL 2u

// andruna_camera_focus's op: focus all the time; focus once and stay there.
#define ANDRUNA_FOCUS_RUN 0u
#define ANDRUNA_FOCUS_SCAN 1u
// andruna_camera_frame.focus's low byte.
#define ANDRUNA_FOCUS_FREE 0u
#define ANDRUNA_FOCUS_SCANNING 1u
#define ANDRUNA_FOCUS_FOCUSED 2u
#define ANDRUNA_FOCUS_NOT_FOCUSED 3u

struct andruna_camera_info {
    uint32_t size;
    uint32_t id;        // 0 .. count-1: back cameras first, then front, then external
    uint32_t facing;
    uint32_t device;    // the same for the ids of one physical camera
    uint32_t modes;     // how many andruna_camera_modes returns
    uint32_t autofocus; // not 0: andruna_camera_focus works
    char name[128];     // UTF-8
};

struct andruna_camera_mode {
    uint32_t width;
    uint32_t height;
    uint32_t max_fps;
    uint32_t min_fps;
};

struct andruna_camera_frame {
    uint32_t size;
    uint32_t width;
    uint32_t height;
    uint32_t focus;     // the last andruna_camera_focus: number << 8 | ANDRUNA_FOCUS_*
    uint64_t sequence;
    int64_t time_ns;    // CLOCK_MONOTONIC
};

#if defined(__cplusplus) && __cplusplus >= 201103L
static_assert(sizeof(struct andruna_camera_info) == 152, "andruna_camera_info");
static_assert(__builtin_offsetof(struct andruna_camera_info, name) == 24, "name");
static_assert(sizeof(struct andruna_camera_mode) == 16, "andruna_camera_mode");
static_assert(sizeof(struct andruna_camera_frame) == 32, "andruna_camera_frame");
static_assert(__builtin_offsetof(struct andruna_camera_frame, time_ns) == 24, "time_ns");
#endif

#define ANDRUNA_CAMERA_WEAK __attribute__((weak))

// The cameras; returns how many there are (may exceed max).
ANDRUNA_CAMERA_WEAK int32_t andruna_camera_list(struct andruna_camera_info* out, uint32_t max);
// A camera's sizes, largest first; returns how many there are, -ENODEV.
ANDRUNA_CAMERA_WEAK int32_t andruna_camera_modes(uint32_t id, struct andruna_camera_mode* out,
                                                 uint32_t max);
// Opens a camera at want's size (the best rate up to want->max_fps); may
// wait for the user's answer to the permission dialog. -EACCES: not
// allowed (or refused by Windows' privacy setting); -ENODEV: no such
// camera; -EINVAL: no such size; -EBUSY: held by another program.
ANDRUNA_CAMERA_WEAK int32_t andruna_camera_open(uint32_t id,
                                                const struct andruna_camera_mode* want,
                                                struct andruna_camera_mode* got,
                                                uint64_t* handle);
ANDRUNA_CAMERA_WEAK int32_t andruna_camera_start(uint64_t handle);
ANDRUNA_CAMERA_WEAK int32_t andruna_camera_stop(uint64_t handle);
// The next start takes a picture: with an image in place of the camera,
// each picture after the first of an answer asks the user for the image
// again (a Cancel keeps it). Hosts before it lack it (weak).
ANDRUNA_CAMERA_WEAK int32_t andruna_camera_picture(uint64_t handle);
// Focuses (ADR 0253); the frames that follow say how request `number` (1 to
// 255) stands. -EOPNOTSUPP: fixed focus (also an image in place of the
// camera). Hosts before it lack it (weak).
ANDRUNA_CAMERA_WEAK int32_t andruna_camera_focus(uint64_t handle, uint32_t op, uint32_t number);
ANDRUNA_CAMERA_WEAK int32_t andruna_camera_close(uint64_t handle);
// Copies the next frame newer than the last one this handle gave; returns
// its bytes. -ETIMEDOUT; -ENODEV: the camera went away; -EINVAL: stopped
// or closed; -ENOSPC: nv12 too small.
ANDRUNA_CAMERA_WEAK int64_t andruna_camera_frame(uint64_t handle, void* nv12, uint64_t capacity,
                                                 int64_t timeout_ns,
                                                 struct andruna_camera_frame* info);
// Encodes an NV12 frame as JPEG (quality 1 to 100); returns its bytes,
// -ENOSPC when it does not fit.
ANDRUNA_CAMERA_WEAK int64_t andruna_camera_jpeg(const void* nv12, uint32_t width,
                                                uint32_t height, uint32_t quality, void* out,
                                                uint64_t capacity);

static inline int andruna_camera_available(void) {
    return andruna_camera_list != 0 && andruna_camera_open != 0 && andruna_camera_frame != 0;
}

#ifdef __cplusplus
}
#endif
