// Andruna: libaudioeffect_jni.so, which android.media.audiofx.AudioEffect
// and Visualizer load in their static initializers. Andruna has no audio
// effects (docs/plan/quality-debt.md), and this library says so in the way
// a device without the effect does:
//
//   queryEffects           lists none, so AcousticEchoCanceler, NoiseSuppressor
//                          and AutomaticGainControl answer that they are not
//                          available, and a voice call library uses its own
//   an effect's constructor and Visualizer's
//                          throw RuntimeException ("Cannot initialize ...
//                          Error: -3"): AOSP's NO_INIT, what an effect that
//                          audioserver does not find gives
//
// No AudioEffect or Visualizer is ever constructed, so the instance natives
// are reached only through a class's own error paths; they answer NO_INIT.

#include <android/log.h>
#include <jni.h>
#include <nativehelper/JNIHelp.h>
#include <nativehelper/jni_macros.h>

namespace {

// AudioEffect's and Visualizer's ERROR_NO_INIT and ERROR_BAD_VALUE.
constexpr jint kNoInit = -3;
constexpr jint kBadValue = -4;

// ---- android.media.audiofx.AudioEffect

void init(JNIEnv*, jclass) {}
void nothing(JNIEnv*, jobject) {}
jboolean no(JNIEnv*, jobject) {
    return JNI_FALSE;
}
jint noInit(JNIEnv*, jobject) {
    return kNoInit;
}
jint noInit_i(JNIEnv*, jobject, jint) {
    return kNoInit;
}
jint noInit_z(JNIEnv*, jobject, jboolean) {
    return kNoInit;
}
jint noInit_B(JNIEnv*, jobject, jbyteArray) {
    return kNoInit;
}
jint noInit_o(JNIEnv*, jobject, jobject) {
    return kNoInit;
}

jint effectSetup(JNIEnv*, jobject, jobject, jstring, jstring, jint, jint, jint, jstring, jintArray,
                 jobjectArray, jobject, jboolean probe) {
    // A probe reports the reason itself (not found: a bad value).
    return probe ? kBadValue : kNoInit;
}
jint effectParameter(JNIEnv*, jobject, jint, jbyteArray, jint, jbyteArray) {
    return kNoInit;
}
jint effectCommand(JNIEnv*, jobject, jint, jint, jbyteArray, jint, jbyteArray) {
    return kNoInit;
}

// An empty list, not null: a device always has effects, so apps go through
// the list without a check.
jobjectArray queryEffects(JNIEnv* env, jclass) {
    jclass c = env->FindClass("android/media/audiofx/AudioEffect$Descriptor");
    return c ? env->NewObjectArray(0, c, nullptr) : nullptr;
}
// AOSP's answer for a session without effects.
jobjectArray queryPreProcessing(JNIEnv*, jclass, jint) {
    return nullptr;
}

// ---- android.media.audiofx.SourceDefaultEffect, StreamDefaultEffect
jint defaultEffectSetup(JNIEnv*, jobject, jstring, jstring, jint, jint, jstring, jintArray) {
    return kNoInit;
}
void defaultEffectRelease(JNIEnv*, jobject, jint) {}

// ---- android.media.audiofx.Visualizer
jint visualizerSetup(JNIEnv*, jobject, jobject, jint, jintArray, jobject) {
    return kNoInit;
}
// The limits of AOSP's Visualizer (effect_visualizer.h, Visualizer.h),
// which are constants there too.
jintArray captureSizeRange(JNIEnv* env, jclass) {
    const jint range[2] = {128, 1024};
    jintArray a = env->NewIntArray(2);
    if (a) env->SetIntArrayRegion(a, 0, 2, range);
    return a;
}
jint maxCaptureRate(JNIEnv*, jclass) {
    return 20000;  // milliHertz
}
jint periodicCapture(JNIEnv*, jobject, jint, jboolean, jboolean) {
    return kNoInit;
}

#define M(name, sig, fn) MAKE_JNI_NATIVE_METHOD(name, sig, fn)
const JNINativeMethod kAudioEffect[] = {
        M("native_init", "()V", init),
        M("native_setup",
          "(Ljava/lang/Object;Ljava/lang/String;Ljava/lang/String;IIILjava/lang/String;"
          "[I[Ljava/lang/Object;Landroid/os/Parcel;Z)I",
          effectSetup),
        M("native_finalize", "()V", nothing),
        M("native_release", "()V", nothing),
        M("native_setEnabled", "(Z)I", noInit_z),
        M("native_getEnabled", "()Z", no),
        M("native_hasControl", "()Z", no),
        M("native_setParameter", "(I[BI[B)I", effectParameter),
        M("native_getParameter", "(I[BI[B)I", effectParameter),
        M("native_command", "(II[BI[B)I", effectCommand),
        M("native_query_effects", "()[Ljava/lang/Object;", queryEffects),
        M("native_query_pre_processing", "(I)[Ljava/lang/Object;", queryPreProcessing),
};

const JNINativeMethod kDefaultEffect[] = {
        M("native_setup", "(Ljava/lang/String;Ljava/lang/String;IILjava/lang/String;[I)I",
          defaultEffectSetup),
        M("native_release", "(I)V", defaultEffectRelease),
};

const JNINativeMethod kVisualizer[] = {
        M("native_init", "()V", init),
        M("native_setup", "(Ljava/lang/Object;I[ILandroid/os/Parcel;)I", visualizerSetup),
        M("native_finalize", "()V", nothing),
        M("native_release", "()V", nothing),
        M("native_setEnabled", "(Z)I", noInit_z),
        M("native_getEnabled", "()Z", no),
        M("getCaptureSizeRange", "()[I", captureSizeRange),
        M("getMaxCaptureRate", "()I", maxCaptureRate),
        M("native_setCaptureSize", "(I)I", noInit_i),
        M("native_getCaptureSize", "()I", noInit),
        M("native_setScalingMode", "(I)I", noInit_i),
        M("native_getScalingMode", "()I", noInit),
        M("native_setMeasurementMode", "(I)I", noInit_i),
        M("native_getMeasurementMode", "()I", noInit),
        M("native_getSamplingRate", "()I", noInit),
        M("native_getWaveForm", "([B)I", noInit_B),
        M("native_getFft", "([B)I", noInit_B),
        M("native_getPeakRms", "(Landroid/media/audiofx/Visualizer$MeasurementPeakRms;)I",
          noInit_o),
        M("native_setPeriodicCapture", "(IZZ)I", periodicCapture),
};
#undef M

template <size_t N>
bool add(JNIEnv* env, const char* cls, const JNINativeMethod (&methods)[N]) {
    jclass c = env->FindClass(cls);
    bool ok = c && env->RegisterNatives(c, methods, N) == JNI_OK;
    if (!ok) {
        // The library's load fails (UnsatisfiedLinkError).
        __android_log_print(ANDROID_LOG_ERROR, "AudioEffects", "%s: natives not registered", cls);
        env->ExceptionClear();
    }
    env->DeleteLocalRef(c);
    return ok;
}

}  // namespace

extern "C" jint JNI_OnLoad(JavaVM* vm, void*) {
    JNIEnv* env = nullptr;
    if (vm->GetEnv(reinterpret_cast<void**>(&env), JNI_VERSION_1_4) != JNI_OK) {
        return JNI_ERR;
    }
    if (!add(env, "android/media/audiofx/AudioEffect", kAudioEffect) ||
        !add(env, "android/media/audiofx/SourceDefaultEffect", kDefaultEffect) ||
        !add(env, "android/media/audiofx/StreamDefaultEffect", kDefaultEffect) ||
        !add(env, "android/media/audiofx/Visualizer", kVisualizer)) {
        return JNI_ERR;
    }
    return JNI_VERSION_1_4;
}
