// Andruna: the legacy camera's pictures for MediaRecorder (ADR 0259).
// libandroid_runtime.so (jni/camera_legacy.cpp) exports
// `andruna_camera_record`; libmedia_jni.so finds it with dlsym.

#pragma once

#include <jni.h>

struct ANativeWindow;

extern "C" {

// Draws the frames of `camera` (an android.hardware.Camera) into `window`
// too, cropped to the shape of width x height, until it is called with a
// null window. A camera without a preview gets one, shown in `preview` (an
// android.view.Surface, or null). The caller's reference to `window` passes
// to it, also when it fails. 0 or a negative errno: -ENODEV for a
// camera that was released.
typedef int (*andruna_camera_record_fn)(JNIEnv* env, jobject camera, jobject preview,
                                        ANativeWindow* window, int width, int height);

}
