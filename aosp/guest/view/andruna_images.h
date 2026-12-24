// Andruna: the consumer end of a buffer queue for the NDK's AImageReader
// (media/mediandk_image.cpp, ADR 0278), in libandruna_view.so, which is
// linked to libgui. android.media.ImageReader has the framework's natives.

#pragma once

#include <stdint.h>

struct AHardwareBuffer;
struct ANativeWindow;

// A queue, and an image acquired from it.
struct andruna_image_queue;
struct andruna_image;

struct andruna_image_info {
    int32_t width;
    int32_t height;
    int32_t crop_left;
    int32_t crop_top;
    int32_t crop_right;
    int32_t crop_bottom;
    int32_t transform;  // NATIVE_WINDOW_TRANSFORM_*
    int32_t dataspace;
    int64_t timestamp;
};

struct andruna_image_plane {
    uint8_t* data;
    uint32_t bytes;
    int32_t pixel_stride;  // 0 for encoded and packed formats
    int32_t row_stride;    // 0 for encoded formats
};

// What a queue tells its consumer, on any thread. They must not call the
// queue.
struct andruna_image_events {
    void (*frame)(void* context);
    // The queue no longer uses `buffer`, whose reference the callee gets.
    void (*removed)(void* context, AHardwareBuffer* buffer);
};

struct andruna_image_functions {
    // Null when the queue cannot be made. `usage` is AHARDWAREBUFFER_USAGE_*.
    andruna_image_queue* (*create)(int32_t width, int32_t height, int32_t hal_format,
                                   int32_t dataspace, uint64_t usage, int32_t max_images);
    // Refuses further frames; images acquired so far stay valid.
    void (*close)(andruna_image_queue* queue);
    // The queue's window, without a reference.
    ANativeWindow* (*window)(andruna_image_queue* queue);
    // No call to the former events is running or comes after this returns.
    void (*listen)(andruna_image_queue* queue, const andruna_image_events* events, void* context);

    // What later images have; false when the queue refuses it.
    bool (*set_size)(andruna_image_queue* queue, int32_t width, int32_t height);
    bool (*set_format)(andruna_image_queue* queue, int32_t hal_format);
    bool (*set_dataspace)(andruna_image_queue* queue, int32_t dataspace);
    bool (*set_usage)(andruna_image_queue* queue, uint64_t usage);
    bool (*set_max_images)(andruna_image_queue* queue, int32_t max_images);

    // The oldest queued image: 0; 1 when there is none; 2 when the consumer
    // holds max_images already; a negative errno otherwise.
    int32_t (*acquire)(andruna_image_queue* queue, andruna_image** image, andruna_image_info* info);
    void (*release)(andruna_image* image);
    // Plane `index` of the image in memory; false when it cannot be read.
    bool (*plane)(andruna_image* image, int32_t index, andruna_image_plane* plane);
    // The image's buffer, valid until the image is released.
    AHardwareBuffer* (*hardware_buffer)(andruna_image* image);
    void (*release_hardware_buffer)(AHardwareBuffer* buffer);
};

// For dlsym.
extern "C" __attribute__((visibility("default"))) const andruna_image_functions*
andruna_view_images();
