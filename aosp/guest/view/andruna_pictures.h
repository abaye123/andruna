// Andruna: pictures from memory for the buffer queue behind a Surface (ADR
// 0278). The camera (jni/camera2_device.cpp) and the video decoders
// (jni/media_common.cpp) have theirs in memory; an image reader for
// YUV_420_888 or JPEG gets them through these functions of
// libandruna_view.so, as buffers a camera or a decoder would queue. Any
// other window is drawn into with ANativeWindow_lock.

#pragma once

#include <stddef.h>
#include <stdint.h>

struct ANativeWindow;

// A picture of `width` x `height` pixels (both even) in an NV12 frame:
// `y` and `cbcr` are its first samples, rows are `stride` bytes apart.
struct andruna_nv12_picture {
    const uint8_t* y;
    const uint8_t* cbcr;
    int32_t stride;
    int32_t width;
    int32_t height;
};

// A producer of the queue behind a window.
struct andruna_pictures;

struct andruna_picture_functions {
    // The format of the pictures the window's consumer reads from memory:
    // HAL_PIXEL_FORMAT_YCbCr_420_888 or HAL_PIXEL_FORMAT_BLOB; 0 for every
    // other window.
    int32_t (*format)(ANativeWindow* window);

    // Connects to that queue as `api` (NATIVE_WINDOW_API_CAMERA, _MEDIA);
    // null when the window has no such format, or when its queue has another
    // producer or lost its consumer.
    andruna_pictures* (*connect)(ANativeWindow* window, int32_t api);
    // Disconnects; the pictures queued so far stay. Null does nothing.
    void (*disconnect)(andruna_pictures* p);

    // Queues a picture. While the consumer has every buffer, they wait
    // `wait_ns` for one. 0; -ENOBUFS when there was none (the picture is
    // dropped); -ENODEV when the consumer is gone; -EINVAL for the wrong
    // format or a wrong size.
    int32_t (*post_nv12)(andruna_pictures* p, const andruna_nv12_picture* picture,
                         int64_t timestamp_ns, int64_t wait_ns);
    // The same with the bytes of an encoded picture (JPEG).
    int32_t (*post_bytes)(andruna_pictures* p, const uint8_t* bytes, size_t size,
                          int64_t timestamp_ns, int64_t wait_ns);

    // For a window that is drawn into: the time of the frames posted from
    // now on.
    void (*drawing_time)(ANativeWindow* window, int64_t timestamp_ns);
    // The drawing is over: the window's queue may get another producer, and
    // its frames have the time of their posting again.
    void (*drawing_done)(ANativeWindow* window);
};

// For dlsym; jni/pictures.h has a helper.
extern "C" __attribute__((visibility("default"))) const andruna_picture_functions*
andruna_view_pictures();
