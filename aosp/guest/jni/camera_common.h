// Andruna: what the camera natives share (ADR 0151): the host's camera list,
// the windows of Java Surfaces, NV12 conversions, and drawing a frame into
// a window.
//
// Frames come from andruna-media's camera host functions as NV12 (BT.601,
// limited range), `width` bytes per row.

#pragma once

#include <jni.h>
#include <stdint.h>
#include <string.h>
#include <system/window.h>

#include <mutex>
#include <string>
#include <vector>

#include "andruna_camera.h"

namespace andruna_camera {

struct Camera {
    andruna_camera_info info;
    std::vector<andruna_camera_mode> modes;  // largest first
};

// The cameras of this process (listed once, as the host does).
const std::vector<Camera>& cameras();

// The ANativeWindow of an android.view.Surface, with one reference the
// caller drops with releaseWindow; null for null or a released surface.
ANativeWindow* surfaceWindow(JNIEnv* env, jobject surface);
void releaseWindow(ANativeWindow* w);

// A new android.view.Surface whose native object is `w` (it takes its own
// reference), or null (libandruna_view.so not loaded).
jobject surfaceObject(JNIEnv* env, ANativeWindow* w);

// A new android.view.Surface on an android.graphics.SurfaceTexture (a
// local reference), or null with the exception cleared.
jobject surfaceOfTexture(JNIEnv* env, jobject surfaceTexture);

// Draws an NV12 frame into `w` (scaled to the window's buffers, rotated
// clockwise by `rotation` degrees, mirrored left to right when `mirror`).
// Buffers in RGBA_8888, RGBX_8888, BGRA_8888 and RGB_565 and those of an
// opaque ImageReader are drawn. The
// window is connected for CPU rendering on first use.
bool drawFrame(ANativeWindow* w, const uint8_t* nv12, int width, int height, int rotation,
               bool mirror);
// Disconnects the CPU producer, so that another one may connect.
void disconnectWindow(ANativeWindow* w);

// NV12 to NV21 (Y, then V U interleaved).
void nv12ToNv21(const uint8_t* src, int w, int h, uint8_t* dst);
// NV12 to YV12 (Y with a stride of align16(w), then V, then U with a
// stride of align16(w / 2)); returns the size.
size_t yv12Size(int w, int h);
void nv12ToYv12(const uint8_t* src, int w, int h, uint8_t* dst);
// NV12 to planes with strides and a chroma pixel stride (YUV_420_888).
void nv12ToPlanes(const uint8_t* src, int w, int h, uint8_t* y, int yStride, uint8_t* cb,
                  uint8_t* cr, int cStride, int cPixelStride);

// Tells how a picture is to be turned: puts an EXIF block with the
// orientation for `degrees` clockwise (a multiple of 90, any sign) at the
// front of the JPEG in `jpeg`'s first `size` bytes, as a camera HAL does
// that does not turn the pixels; returns the new size. Nothing for 0
// degrees or what is not a JPEG.
size_t setJpegRotation(std::vector<uint8_t>* jpeg, size_t size, int degrees);

// The JavaVM's environment for the calling thread, attaching it when it is
// not (detached when the thread ends).
JNIEnv* threadEnv();

}  // namespace andruna_camera
