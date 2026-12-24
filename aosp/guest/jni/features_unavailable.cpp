// Andruna: natives of framework classes whose AOSP JNI needs a service,
// HAL or library that Andruna does not have. Each one answers as an
// Android device without the feature does, through the class's own
// "unsupported" path. None of them reports an operation as done that was
// not done:
//
//   DebugStore             the crash-report event store (a Rust library)
//                          is not built: no event is recorded
//   PerformanceHintManager no power HAL: nativeAcquireManager answers 0 and
//                          the class reports the service as not found
//   IncrementalManager     no incremental file system
//   VerityUtils            no fs-verity: enabling fails with EOPNOTSUPP,
//                          the queries answer "not enabled" or ENODATA
//   ProtoLogNative         protolog's Perfetto back end: no tracing
//                          service, so nothing is written (logcat output
//                          stays with the Java side)
//   DisplayManagerGlobal   nSignalNativeCallbacks: no NDK display callbacks
//                          are registered (libandroid is not built)
//   MotionPredictor        no prediction model: prediction is not available
//                          and no event is predicted
//   SELinux                no SELinux: disabled, no contexts, every access
//                          allowed (AOSP's own answers when it is off)
//
// @CriticalNative methods take no JNIEnv or jclass; the others do.

#include <errno.h>
#include <stdint.h>
#include <jni.h>
#include <nativehelper/JNIHelp.h>

#include <new>

#include "andruna_jni.h"

namespace {

// ---- com.android.internal.os.DebugStore
jlong debugStoreBegin(JNIEnv*, jclass, jstring, jobject) {
    return 0;
}
void debugStoreEnd(JNIEnv*, jclass, jlong, jobject) {}
void debugStoreRecord(JNIEnv*, jclass, jstring, jobject) {}

// ---- android.os.PerformanceHintManager
jlong hintAcquireManager(JNIEnv*, jclass) {
    return 0;  // PerformanceHintManager.create throws ServiceNotFoundException
}
jlong hintCreateSession(JNIEnv*, jclass, jlong, jintArray, jlong) {
    return 0;  // createHintSession answers null
}
jlong hintPreferredRate(JNIEnv*, jclass, jlong) {
    return -1;  // not supported
}
jintArray hintThreadIds(JNIEnv*, jclass, jlong) {
    return nullptr;
}
void hintVoid_j(JNIEnv*, jclass, jlong) {}
void hintVoid_jj(JNIEnv*, jclass, jlong, jlong) {}
void hintVoid_jjjjj(JNIEnv*, jclass, jlong, jlong, jlong, jlong, jlong) {}
void hintVoid_ji(JNIEnv*, jclass, jlong, jint) {}
void hintVoid_jz(JNIEnv*, jclass, jlong, jboolean) {}
void hintVoid_jI(JNIEnv*, jclass, jlong, jintArray) {}

// ---- android.os.incremental.IncrementalManager
jboolean incFalse(JNIEnv*, jclass) {
    return JNI_FALSE;
}
jboolean incFalse_i(JNIEnv*, jclass, jint) {
    return JNI_FALSE;
}
jboolean incFalse_s(JNIEnv*, jclass, jstring) {
    return JNI_FALSE;
}
jbyteArray incSignature(JNIEnv*, jclass, jstring) {
    return nullptr;
}

// ---- com.android.internal.security.VerityUtils
jint verityEnable(JNIEnv*, jclass, jstring) {
    return EOPNOTSUPP;  // errno, as the Java side expects
}
jint verityEnableFd(JNIEnv*, jclass, jint) {
    return EOPNOTSUPP;
}
jint verityMeasure(JNIEnv*, jclass, jstring, jbyteArray) {
    return -ENODATA;  // the file has no fs-verity digest
}
jint verityStatx(JNIEnv*, jclass, jstring) {
    return 0;  // fs-verity not enabled on the file
}

// ---- com.android.internal.protolog.ProtoLogNative
void protologInit() {}  // @CriticalNative
void protologLogLong(JNIEnv*, jclass, jint, jstring, jlong, jlong, jint, jlongArray,
                     jobjectArray) {}
void protologLogString(JNIEnv*, jclass, jint, jstring, jstring, jlong, jint, jlongArray,
                       jobjectArray) {}

// ---- android.hardware.display.DisplayManagerGlobal
void signalNativeCallbacks(JNIEnv*, jclass, jfloat) {}

// ---- android.view.MotionPredictor
// An object of its own for each predictor: NativeAllocationRegistry takes
// no null pointer.
struct NoPredictor {};
void predictorRelease(void* p) {
    delete static_cast<NoPredictor*>(p);
}
jlong predictorFinalizer(JNIEnv*, jclass) {
    return reinterpret_cast<jlong>(&predictorRelease);
}
jlong predictorCreate(JNIEnv*, jclass, jint) {
    return reinterpret_cast<jlong>(new NoPredictor);
}
void predictorRecord(JNIEnv*, jclass, jlong, jobject) {}
jobject predictorPredict(JNIEnv*, jclass, jlong, jlong) {
    return nullptr;  // no prediction for this time
}
jboolean predictorAvailable(JNIEnv*, jclass, jlong, jint, jint) {
    return JNI_FALSE;
}

// ---- android.os.SELinux
jboolean selinuxFalse(JNIEnv*, jclass) {
    return JNI_FALSE;
}
jstring selinuxContext(JNIEnv*, jclass) {
    return nullptr;
}
jstring selinuxContext_o(JNIEnv*, jclass, jobject) {
    return nullptr;
}
jstring selinuxContext_i(JNIEnv*, jclass, jint) {
    return nullptr;
}
jboolean selinuxSet_s(JNIEnv*, jclass, jstring) {
    return JNI_FALSE;  // the context was not set
}
jboolean selinuxSet_ss(JNIEnv*, jclass, jstring, jstring) {
    return JNI_FALSE;
}
jboolean selinuxAllowed(JNIEnv*, jclass, jstring, jstring, jstring, jstring) {
    return JNI_TRUE;
}
jboolean selinuxRestorecon(JNIEnv*, jclass, jstring, jint) {
    return JNI_TRUE;  // no labels, so none to restore
}

#define M(name, sig, fn) {name, sig, reinterpret_cast<void*>(fn)}

const JNINativeMethod gDebugStore[] = {
        M("beginEventNative", "(Ljava/lang/String;Ljava/util/List;)J", debugStoreBegin),
        M("endEventNative", "(JLjava/util/List;)V", debugStoreEnd),
        M("recordEventNative", "(Ljava/lang/String;Ljava/util/List;)V", debugStoreRecord),
};

const JNINativeMethod gHint[] = {
        M("nativeAcquireManager", "()J", hintAcquireManager),
        M("nativeGetPreferredUpdateRateNanos", "(J)J", hintPreferredRate),
        M("nativeCreateSession", "(J[IJ)J", hintCreateSession),
        M("nativeUpdateTargetWorkDuration", "(JJ)V", hintVoid_jj),
        M("nativeReportActualWorkDuration", "(JJ)V", hintVoid_jj),
        M("nativeReportActualWorkDuration", "(JJJJJ)V", hintVoid_jjjjj),
        M("nativeCloseSession", "(J)V", hintVoid_j),
        M("nativeSendHint", "(JI)V", hintVoid_ji),
        M("nativeSetThreads", "(J[I)V", hintVoid_jI),
        M("nativeGetThreadIds", "(J)[I", hintThreadIds),
        M("nativeSetPreferPowerEfficiency", "(JZ)V", hintVoid_jz),
};

const JNINativeMethod gIncremental[] = {
        M("nativeIsEnabled", "()Z", incFalse),
        M("nativeIsV2Available", "()Z", incFalse),
        M("nativeIsIncrementalPath", "(Ljava/lang/String;)Z", incFalse_s),
        M("nativeIsIncrementalFd", "(I)Z", incFalse_i),
        M("nativeUnsafeGetFileSignature", "(Ljava/lang/String;)[B", incSignature),
};

const JNINativeMethod gVerity[] = {
        M("enableFsverityNative", "(Ljava/lang/String;)I", verityEnable),
        M("enableFsverityForFdNative", "(I)I", verityEnableFd),
        M("measureFsverityNative", "(Ljava/lang/String;[B)I", verityMeasure),
        M("statxForFsverityNative", "(Ljava/lang/String;)I", verityStatx),
};

const JNINativeMethod gProtoLog[] = {
        M("init", "()V", protologInit),
        M("log", "(ILjava/lang/String;JJI[J[Ljava/lang/Object;)V", protologLogLong),
        M("log", "(ILjava/lang/String;Ljava/lang/String;JI[J[Ljava/lang/Object;)V",
          protologLogString),
};

const JNINativeMethod gDisplayManagerGlobal[] = {
        M("nSignalNativeCallbacks", "(F)V", signalNativeCallbacks),
};

const JNINativeMethod gMotionPredictor[] = {
        M("nativeInitialize", "(I)J", predictorCreate),
        M("nativeGetNativeMotionPredictorFinalizer", "()J", predictorFinalizer),
        M("nativeRecord", "(JLandroid/view/MotionEvent;)V", predictorRecord),
        M("nativePredict", "(JJ)Landroid/view/MotionEvent;", predictorPredict),
        M("nativeIsPredictionAvailable", "(JII)Z", predictorAvailable),
};

const JNINativeMethod gSelinux[] = {
        M("isSELinuxEnabled", "()Z", selinuxFalse),
        M("isSELinuxEnforced", "()Z", selinuxFalse),
        M("getContext", "()Ljava/lang/String;", selinuxContext),
        M("getPidContext", "(I)Ljava/lang/String;", selinuxContext_i),
        M("getFileContext", "(Ljava/lang/String;)Ljava/lang/String;", selinuxContext_o),
        M("getFileContext", "(Ljava/io/FileDescriptor;)Ljava/lang/String;", selinuxContext_o),
        M("getPeerContext", "(Ljava/io/FileDescriptor;)Ljava/lang/String;", selinuxContext_o),
        M("fileSelabelLookup", "(Ljava/lang/String;)Ljava/lang/String;", selinuxContext_o),
        M("setFSCreateContext", "(Ljava/lang/String;)Z", selinuxSet_s),
        M("setFileContext", "(Ljava/lang/String;Ljava/lang/String;)Z", selinuxSet_ss),
        M("checkSELinuxAccess",
          "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Z",
          selinuxAllowed),
        M("native_restorecon", "(Ljava/lang/String;I)Z", selinuxRestorecon),
};

#undef M

struct Table {
    const char* cls;
    const JNINativeMethod* methods;
    int count;
};

#define T(cls, arr) {cls, arr, static_cast<int>(sizeof(arr) / sizeof(arr[0]))}
const Table gTables[] = {
        T("com/android/internal/os/DebugStore", gDebugStore),
        T("android/os/PerformanceHintManager", gHint),
        T("android/os/incremental/IncrementalManager", gIncremental),
        T("com/android/internal/security/VerityUtils", gVerity),
        T("com/android/internal/protolog/ProtoLogNative", gProtoLog),
        T("android/hardware/display/DisplayManagerGlobal", gDisplayManagerGlobal),
        T("android/view/MotionPredictor", gMotionPredictor),
        T("android/os/SELinux", gSelinux),
};
#undef T

}  // namespace

int register_andruna_features_unavailable(JNIEnv* env) {
    for (const Table& t : gTables) {
        if (int r = andrunaRegisterNatives(env, t.cls, t.methods, t.count); r < 0) {
            return r;
        }
    }
    return 0;
}
