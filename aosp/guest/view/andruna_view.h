// Andruna's view natives (libandruna_view.so, docs/decisions/0085): the
// natives of android.view.Surface, SurfaceControl, SurfaceSession and
// android.graphics.BLASTBufferQueue over sysd's compositor surfaces.

#pragma once

#include <jni.h>

struct ANativeWindow;

namespace android {
class Parcel;
}

// The native Parcel of an android.os.Parcel, or null for null.
android::Parcel* andruna_view_parcel(JNIEnv* env, jobject parcel);

extern "C" {

// Registers the natives; libandroid_runtime calls it after the graphics
// natives (aosp/guest/graphics/graphics_jni_loader.cpp). 0 on success.
int andruna_view_register(JNIEnv* env);

// The window of a Java Surface with one more reference (released with
// ANativeWindow_release), or null: libandroid's ANativeWindow_fromSurface.
ANativeWindow* andruna_view_surface_window(JNIEnv* env, jobject surface);

// A Java Surface holding its own reference to `window` (null for null).
jobject andruna_view_surface_object(JNIEnv* env, ANativeWindow* window);

}
