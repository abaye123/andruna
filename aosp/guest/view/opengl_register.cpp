// The natives of android.opengl (EGL14, EGL15, EGLExt, GLES10 to GLES32),
// com.google.android.gles_jni (EGLImpl, GLImpl, what GLSurfaceView's
// javax.microedition.khronos API runs on), android.graphics.SurfaceTexture
// and android.view.TextureView: the framework's own JNI sources
// (frameworks/base/core/jni/android_opengl_*.cpp, android/opengl/util.cpp
// for Visibility, GLUtils and ETC1,
// com_google_android_gles_jni_*.cpp, android_graphics_SurfaceTexture.cpp and
// android_view_TextureView.cpp),
// built into libandruna_view.so in the hwui stage, which links libgui,
// libnativedisplay and andruna-gles' guest EGL and OpenGL ES libraries
// (docs/decisions/0120). On Android they are part of libandroid_runtime;
// here the hwui stage has the graphics libraries they need.
//
// This file defines what those sources take from the rest of
// libandroid_runtime, all hidden in this library:
// - AndroidRuntime::registerNativeMethods, without aborting on failure,
//   and the process's JavaVM and JNIEnv;
// - android_view_Surface_getNativeWindow: the window of a Surface
//   (Andruna's view natives, andruna_view.cpp);
// - egl_get_init_count of Android's libEGL.
// image_buffers.cpp has the rest.

#include <EGL/egl.h>
#include <android_runtime/AndroidRuntime.h>
#include <android_runtime/android_graphics_SurfaceTexture.h>
#include <android_runtime/android_view_Surface.h>
#include <gui/IGraphicBufferProducer.h>
#include <gui/Surface.h>
#include <jni.h>
#include <log/log.h>
#include <private/EGL/display.h>
#include <system/window.h>

#include "andruna_view.h"

#undef LOG_TAG
#define LOG_TAG "AndrunaView"

namespace android {

int AndroidRuntime::registerNativeMethods(JNIEnv* env, const char* className,
                                          const JNINativeMethod* methods, int count) {
    jclass cls = env->FindClass(className);
    if (cls == nullptr) {
        env->ExceptionClear();
        ALOGW("%s is not in the framework; its natives are not registered", className);
        return -1;
    }
    int r = env->RegisterNatives(cls, methods, count);
    env->DeleteLocalRef(cls);
    if (r != JNI_OK) {
        env->ExceptionClear();
        ALOGE("%s: natives not registered", className);
        return -1;
    }
    return 0;
}

sp<ANativeWindow> android_view_Surface_getNativeWindow(JNIEnv* env, jobject surface) {
    ANativeWindow* w = andruna_view_surface_window(env, surface);
    sp<ANativeWindow> r = w;
    if (w != nullptr) w->common.decRef(&w->common);
    return r;
}

namespace {
JavaVM* gJavaVm;
}  // namespace

JavaVM* AndroidRuntime::getJavaVM() {
    return gJavaVm;
}

JNIEnv* AndroidRuntime::getJNIEnv() {
    JNIEnv* env = nullptr;
    if (gJavaVm == nullptr ||
        gJavaVm->GetEnv(reinterpret_cast<void**>(&env), JNI_VERSION_1_4) != JNI_OK) {
        return nullptr;
    }
    return env;
}

int egl_get_init_count(EGLDisplay dpy) {
    // andruna-gles keeps no count: a display counts as initialized once.
    return dpy != EGL_NO_DISPLAY ? 1 : 0;
}

}  // namespace android

extern int register_com_google_android_gles_jni_EGLImpl(JNIEnv* env);
extern int register_com_google_android_gles_jni_GLImpl(JNIEnv* env);
extern int register_android_opengl_jni_EGL14(JNIEnv* env);
extern int register_android_opengl_jni_EGL15(JNIEnv* env);
extern int register_android_opengl_jni_EGLExt(JNIEnv* env);
extern int register_android_opengl_jni_GLES10(JNIEnv* env);
extern int register_android_opengl_jni_GLES10Ext(JNIEnv* env);
extern int register_android_opengl_jni_GLES11(JNIEnv* env);
extern int register_android_opengl_jni_GLES11Ext(JNIEnv* env);
extern int register_android_opengl_jni_GLES20(JNIEnv* env);
extern int register_android_opengl_jni_GLES30(JNIEnv* env);
extern int register_android_opengl_jni_GLES31(JNIEnv* env);
extern int register_android_opengl_jni_GLES31Ext(JNIEnv* env);
extern int register_android_opengl_jni_GLES32(JNIEnv* env);
namespace android {
extern int register_android_graphics_SurfaceTexture(JNIEnv* env);
extern int register_android_view_TextureView(JNIEnv* env);
extern int register_android_opengl_classes(JNIEnv* env);
}

// Registers every class's natives; a class that fails is logged and left
// out. Returns how many failed.
int andruna_opengl_register(JNIEnv* env) {
    env->GetJavaVM(&android::gJavaVm);
    int (*const regs[])(JNIEnv*) = {
            register_com_google_android_gles_jni_EGLImpl, register_com_google_android_gles_jni_GLImpl,
            register_android_opengl_jni_EGL14,           register_android_opengl_jni_EGL15,
            register_android_opengl_jni_EGLExt,          register_android_opengl_jni_GLES10,
            register_android_opengl_jni_GLES10Ext,       register_android_opengl_jni_GLES11,
            register_android_opengl_jni_GLES11Ext,       register_android_opengl_jni_GLES20,
            register_android_opengl_jni_GLES30,          register_android_opengl_jni_GLES31,
            register_android_opengl_jni_GLES31Ext,       register_android_opengl_jni_GLES32,
            android::register_android_graphics_SurfaceTexture,
            android::register_android_view_TextureView,
            // android.opengl.Visibility, GLUtils and ETC1.
            android::register_android_opengl_classes,
    };
    int failed = 0;
    for (auto reg : regs) {
        if (reg(env) < 0) failed++;
    }
    ALOGI("android.opengl, SurfaceTexture and TextureView: %zu classes, %d not registered",
          std::size(regs), failed);
    return failed;
}
