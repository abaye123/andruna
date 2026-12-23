// Andruna: a Surface whose pictures guest code gets in memory (ADR 0258),
// for MediaCodec's and MediaRecorder's input surfaces. On Android they are
// the producer end of a BufferQueue whose consumer hands graphic buffers to
// the encoder; here a libgui CpuConsumer reads them back (ADR 0072).
//
// Implemented by libandruna_view.so (input_surface.cpp), looked up with
// dlsym by libmedia_jni.so and libmediandk.so
// (aosp/guest/media/input_surface.cpp).

#pragma once

#include <jni.h>
#include <stdint.h>

struct ANativeWindow;

struct andruna_input_picture {
    const uint8_t* pixels;  // the crop rectangle's first pixel
    uint32_t stride;        // bytes of a row
    int32_t format;         // HAL_PIXEL_FORMAT_*
    int32_t width, height;  // of the crop rectangle
    uint32_t transform;     // NATIVE_WINDOW_TRANSFORM_* to show it upright
    int64_t time_ns;
};

#ifdef __cplusplus
extern "C" {
#endif

// One picture, on the thread that queued it; valid during the call. The
// producer waits meanwhile, as for a busy encoder.
typedef void (*andruna_input_picture_fn)(void* user, const struct andruna_input_picture* picture);

// Null when there is no buffer queue. Pictures stay in the queue until
// andruna_input_surface_run.
typedef void* (*andruna_input_surface_create_fn)(int32_t width, int32_t height,
                                                 andruna_input_picture_fn fn, void* user);
// The producer end, with a reference for the caller.
typedef struct ANativeWindow* (*andruna_input_surface_window_fn)(void* surface);
// An android.view.Surface of it; null with an exception pending.
typedef jobject (*andruna_input_surface_object_fn)(JNIEnv* env, void* surface);
typedef void (*andruna_input_surface_size_fn)(void* surface, int32_t width, int32_t height);
// Delivers pictures from now on (first those waiting), or stops doing so;
// when it returns after a stop, `fn` is not running. Not from `fn`.
typedef void (*andruna_input_surface_run_fn)(void* surface, int32_t on);
// Stops, and leaves the producer without a consumer.
typedef void (*andruna_input_surface_close_fn)(void* surface);

#ifdef __cplusplus
}
#endif
