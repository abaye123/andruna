// Andruna: registrations of framework natives whose AOSP JNI sources need
// libraries Andruna does not build (aosp/guest/jni). Force-included into
// AndroidRuntime.cpp, whose registration table (andruna_reg_jni.inc) names
// them. Each answers as the device without the feature does: tracing
// disabled, no performance hints, no fs-verity, no incremental
// file system, no audio output; the camera and the sensors on the host's. Natives
// of these classes that are not listed stay
// unregistered and throw UnsatisfiedLinkError.

#pragma once

#include <android/log.h>
#include <jni.h>

// Registers `methods` on `cls`. A class or method the framework jar does
// not have (it changed under the table) is logged and left out instead of
// ending the process: these classes are optional features.
inline int andrunaRegisterNatives(JNIEnv* env, const char* cls, const JNINativeMethod* methods,
                                  int count) {
    jclass c = env->FindClass(cls);
    if (c == nullptr) {
        env->ExceptionClear();
        __android_log_print(ANDROID_LOG_WARN, "AndrunaJni", "%s not found; natives not registered",
                            cls);
        return 0;
    }
    if (env->RegisterNatives(c, methods, count) < 0) {
        env->ExceptionClear();
        __android_log_print(ANDROID_LOG_WARN, "AndrunaJni", "%s: RegisterNatives failed (%s)", cls,
                            count == 1 ? methods[0].name : "table");
    }
    env->DeleteLocalRef(c);
    return 0;
}

// sensor_jni.cpp (ADR 0167)
int register_andruna_sensors(JNIEnv* env);
// perfetto_sdk_disabled.cpp
int register_andruna_perfetto_sdk(JNIEnv* env);
// debug_partial.cpp
int register_andruna_os_Debug(JNIEnv* env);
// features_unavailable.cpp
int register_andruna_features_unavailable(JNIEnv* env);
// audio_none.cpp
int register_andruna_audio_none(JNIEnv* env);
// audio_wasapi.cpp
int register_andruna_audio_wasapi(JNIEnv* env);
// camera_legacy.cpp
int register_andruna_camera_legacy(JNIEnv* env);
// camera2_metadata.cpp
int register_andruna_camera2_metadata(JNIEnv* env);
// public_format.cpp
int register_andruna_public_format(JNIEnv* env);
// camera2_device.cpp
int register_andruna_camera2(JNIEnv* env);
