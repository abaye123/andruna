// Andruna: the image queues behind android.media.ImageReader (ADR 0156).
//
// On Android an ImageReader is the consumer end of a BufferQueue of
// gralloc buffers. Andruna's gralloc has no YCbCr or BLOB buffers (ADR
// 0072), so an ImageReader's Surface is an ANativeWindow of this file whose
// images are in CPU memory. Producers:
//
// - the camera (camera2_device.cpp) posts its frames with postNv12 (YUV,
//   PRIVATE) and its JPEG pictures with postBytes (BLOB);
// - code that draws with the CPU (Surface.lockCanvas, ANativeWindow_lock)
//   locks and posts RGBA_8888, RGBX_8888, BGRA_8888 and RGB_565 images.
//
// Producers that need graphic buffers (EGL, a video decoder's output, a
// virtual display) are refused: dequeueBuffer fails with -ENOSYS.

#pragma once

#include <stddef.h>
#include <stdint.h>
#include <system/window.h>

namespace andruna_image {

struct Queue;

// The queue behind `w`, or null when `w` is another kind of window.
Queue* queueOf(ANativeWindow* w);

int width(const Queue* q);
int height(const Queue* q);
int halFormat(const Queue* q);  // HAL_PIXEL_FORMAT_*
int dataspace(const Queue* q);

// Posts an NV12 frame of the queue's size (YCbCr_420_888 and PRIVATE
// queues). 0; -ENOBUFS when the consumer holds every image (the frame is
// dropped); -ENODEV when the reader was closed; -EINVAL for another format
// or size.
int postNv12(Queue* q, const uint8_t* nv12, int w, int h, int64_t timestampNs);
// Posts encoded bytes (a BLOB queue: JPEG). Same results.
int postBytes(Queue* q, const uint8_t* bytes, size_t size, int64_t timestampNs);

}  // namespace andruna_image

// The same queues for libmediandk.so's AImageReader and for video decoders
// drawing into an image reader (ADR 0198), exported by
// libandroid_runtime.so. A queue is its ANativeWindow.
extern "C" {

struct andruna_image_info {
    uint32_t size;
    int32_t width;
    int32_t height;
    int32_t stride;  // pixels per row (RGB formats), bytes per Y row (YUV)
    int32_t format;  // HAL_PIXEL_FORMAT_*
    int32_t dataspace;
    int64_t timestamp;
    uint8_t* data;
    uint64_t bytes;
};

#define ANDRUNA_IMAGE_EXPORT __attribute__((visibility("default")))

// A new queue; andruna_image_queue_close() drops the creator's reference
// and refuses further frames. Acquired images stay valid.
ANDRUNA_IMAGE_EXPORT ANativeWindow* andruna_image_queue_create(int32_t width, int32_t height,
                                                               int32_t hal_format,
                                                               int32_t dataspace, uint64_t usage,
                                                               int32_t max_images);
ANDRUNA_IMAGE_EXPORT void andruna_image_queue_close(ANativeWindow* queue);
// Calls `fn` on the producer's thread after each frame; `fn` must not call
// the queue. No call is running or comes after this returns with another
// function or null.
ANDRUNA_IMAGE_EXPORT void andruna_image_queue_listen(ANativeWindow* queue, void (*fn)(void*),
                                                     void* context);
// What later images have; 0 or a negative value leaves a setting as it is.
ANDRUNA_IMAGE_EXPORT void andruna_image_queue_set(ANativeWindow* queue, int32_t width,
                                                  int32_t height, int32_t hal_format,
                                                  int32_t max_images);
// The oldest queued image: 0; 1 when there is none; 2 when the consumer
// holds max_images already.
ANDRUNA_IMAGE_EXPORT int32_t andruna_image_queue_acquire(ANativeWindow* queue, void** image,
                                                         andruna_image_info* info);
ANDRUNA_IMAGE_EXPORT void andruna_image_queue_release(void* image);
// Posts the rectangle (x, y, w, h) of an NV12 frame, at its own size as a
// decoder does on Android. 0; -EINVAL when `window` is not such a queue or
// not of a YUV or PRIVATE format; else as postNv12.
ANDRUNA_IMAGE_EXPORT int32_t andruna_image_queue_post_frame(ANativeWindow* window,
                                                            const uint8_t* nv12, uint64_t bytes,
                                                            int32_t stride, int32_t slice_height,
                                                            int32_t x, int32_t y, int32_t w,
                                                            int32_t h, int64_t timestamp_ns);

}  // extern "C"
