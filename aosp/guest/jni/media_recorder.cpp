// Andruna: android.media.MediaRecorder's natives for audio (ADR 0176), on
// the host's recorder (aosp/guest/media/andruna_recorder.h): the default
// microphone, captured by sysd after the package's RECORD_AUDIO check,
// encoded by Windows Media Foundation.
//
//   setAudioSource      any microphone source records the default input
//   setOutputFormat,    MPEG_4 or THREE_GPP with AAC, THREE_GPP, MPEG_4 or
//   setAudioEncoder     DEFAULT with AMR_NB (or DEFAULT), AMR_NB (raw) with
//                       AMR_NB, AAC_ADTS with AAC; other pairs fail in
//                       prepare with IOException, as on a device without
//                       the encoder
//   setParameter        audio-param-sampling-rate, -number-of-channels,
//                       -encoding-bitrate, max-duration, max-filesize
//   _setOutputFile      the file descriptor the file is written to while it
//                       is recorded: up to its last second it is playable
//                       when the process ends without stop (ADR 0235). A
//                       pipe takes the formats that are only appended to
//                       (AAC_ADTS, raw AMR_NB)
//   _prepare            opens the capture through sysd and the encoder:
//                       IOException without a microphone or an encoder,
//                       RuntimeException without RECORD_AUDIO (or with
//                       Windows' microphone setting off)
//   start, pause,       pause leaves the paused time out of the file
//   resume, stop        stop ends the file; RuntimeException when nothing
//                       was recorded, as Android's stop, or when the file
//                       could not be written
//   reset, release      end the file of a recording not stopped
//   getMaxAmplitude     the largest sample magnitude since the last call
//   events              MEDIA_RECORDER_INFO_MAX_DURATION_REACHED and
//                       _MAX_FILESIZE_REACHED; MEDIA_RECORDER_ERROR_UNKNOWN
//                       when the microphone goes away while recording or
//                       the file cannot be written
// A video source fails in prepare with IOException (no video recording
// yet, quality debt).

#include <errno.h>
#include <fcntl.h>
#include <jni.h>
#include <nativehelper/JNIHelp.h>
#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include <android/log.h>

#include <atomic>
#include <mutex>
#include <string>
#include <vector>

#include "andruna_recorder.h"
#include "media_common.h"

namespace andruna_media {
namespace {

constexpr const char* kTag = "MediaRecorder-JNI";
constexpr jint MEDIA_RECORDER_EVENT_ERROR = 1;
constexpr jint MEDIA_RECORDER_EVENT_INFO = 2;
constexpr jint MEDIA_RECORDER_ERROR_UNKNOWN = 1;

enum class State { Initial, SourceSet, FormatSet, Prepared, Recording, Paused };

struct Recorder {
    std::mutex m;
    State state = State::Initial;
    bool audio = false;
    bool video = false;
    andruna_recorder_config cfg{};
    int fd = -1;
    // The file's writes: by the event thread while it runs, else by the
    // thread that ends the recording.
    uint64_t appended = 0;  // where the bytes written so far end
    int writeError = 0;
    uint64_t handle = 0;
    jobject weakRef = nullptr;  // global: the WeakReference<MediaRecorder>
    pthread_t events{};
    bool eventsRunning = false;
    std::atomic<bool> stopEvents{false};
};

jfieldID gContext;  // MediaRecorder.mNativeContext
jclass gClass;
jmethodID gPost;  // MediaRecorder.postEventFromNative

Recorder* recorderOf(JNIEnv* env, jobject thiz) {
    return reinterpret_cast<Recorder*>(env->GetLongField(thiz, gContext));
}

Recorder* need(JNIEnv* env, jobject thiz) {
    Recorder* r = recorderOf(env, thiz);
    if (!r) jniThrowException(env, "java/lang/IllegalStateException", "released");
    return r;
}

void illegalState(JNIEnv* env, const char* what) {
    jniThrowException(env, "java/lang/IllegalStateException", what);
}

void resetConfig(Recorder* r) {
    r->cfg = andruna_recorder_config{};
    r->cfg.size = sizeof(r->cfg);
}

// Writes all of `data` at `offset`; 0 or an errno value.
int writeAt(Recorder* r, uint64_t offset, const uint8_t* data, size_t len) {
    while (len > 0) {
        ssize_t w = pwrite(r->fd, data, len, off_t(offset));
        // A pipe has no offsets, but takes what comes next.
        if (w < 0 && errno == ESPIPE && offset == r->appended) w = write(r->fd, data, len);
        if (w < 0 && errno == EINTR) continue;
        if (w <= 0) return w < 0 ? errno : EIO;
        data += w;
        len -= size_t(w);
        offset += uint64_t(w);
        if (offset > r->appended) r->appended = offset;
    }
    return 0;
}

// Does the writes the file has now. After an error the rest is dropped.
void writeOut(Recorder* r) {
    std::vector<uint8_t> buf(64 * 1024);
    for (;;) {
        uint64_t offset = 0;
        int64_t n = andruna_recorder_take(r->handle, &offset, buf.data(), uint32_t(buf.size()));
        if (n <= 0) return;
        if (r->writeError != 0) continue;
        r->writeError = writeAt(r, offset, buf.data(), size_t(n));
        if (r->writeError != 0) {
            __android_log_print(ANDROID_LOG_WARN, kTag, "cannot write the output file (%d)",
                                r->writeError);
        }
    }
}

void* eventMain(void* p) {
    auto* r = static_cast<Recorder*>(p);
    ScopedAttach attach("MediaRecorder events");
    JNIEnv* env = attach.env();
    bool failed = false;
    while (!r->stopEvents.load()) {
        int32_t e = andruna_recorder_event(r->handle, 200ll * 1000000);
        writeOut(r);
        if (e == 0 && r->writeError != 0 && !failed) {
            failed = true;
            e = -r->writeError;
        }
        if (e == 0) continue;
        if (!env || !r->weakRef) continue;
        if (e > 0) {
            env->CallStaticVoidMethod(gClass, gPost, r->weakRef, MEDIA_RECORDER_EVENT_INFO, e, 0,
                                      nullptr);
        } else {
            __android_log_print(ANDROID_LOG_WARN, kTag, "the recording failed (error %d)", e);
            env->CallStaticVoidMethod(gClass, gPost, r->weakRef, MEDIA_RECORDER_EVENT_ERROR,
                                      MEDIA_RECORDER_ERROR_UNKNOWN, 0, nullptr);
        }
        if (env->ExceptionCheck()) env->ExceptionClear();
    }
    return nullptr;
}

void stopEventThread(Recorder* r) {
    if (!r->eventsRunning) return;
    r->stopEvents = true;
    pthread_join(r->events, nullptr);
    r->eventsRunning = false;
    r->stopEvents = false;
}

// Closes the host recorder. The file of a recording not stopped ends, as
// Android's reset and release do.
void closeHost(Recorder* r) {
    if (r->handle == 0) return;
    stopEventThread(r);
    if (r->state == State::Recording || r->state == State::Paused) {
        andruna_recorder_stop(r->handle, nullptr);
        writeOut(r);
    }
    andruna_recorder_close(r->handle);
    r->handle = 0;
}

void resetAll(Recorder* r) {
    closeHost(r);
    if (r->fd >= 0) close(r->fd);
    r->fd = -1;
    r->appended = 0;
    r->writeError = 0;
    r->audio = r->video = false;
    r->state = State::Initial;
    resetConfig(r);
}

void nativeInit(JNIEnv*, jclass) {}

void nativeSetup(JNIEnv* env, jobject thiz, jobject weakThis, jstring, jobject) {
    auto* r = new Recorder();
    resetConfig(r);
    r->weakRef = env->NewGlobalRef(weakThis);
    env->SetLongField(thiz, gContext, reinterpret_cast<jlong>(r));
}

void nativeSetupStrings(JNIEnv* env, jobject thiz, jobject weakThis, jstring a, jstring) {
    nativeSetup(env, thiz, weakThis, a, nullptr);
}

void nativeRelease(JNIEnv* env, jobject thiz) {
    Recorder* r = recorderOf(env, thiz);
    if (!r) return;
    env->SetLongField(thiz, gContext, 0);
    {
        std::lock_guard<std::mutex> l(r->m);
        resetAll(r);
    }
    if (r->weakRef) env->DeleteGlobalRef(r->weakRef);
    delete r;
}

void nativeReset(JNIEnv* env, jobject thiz) {
    Recorder* r = need(env, thiz);
    if (!r) return;
    std::lock_guard<std::mutex> l(r->m);
    resetAll(r);
}

void setAudioSource(JNIEnv* env, jobject thiz, jint) {
    Recorder* r = need(env, thiz);
    if (!r) return;
    std::lock_guard<std::mutex> l(r->m);
    if (r->state != State::Initial && r->state != State::SourceSet) {
        return illegalState(env, "setAudioSource called in an invalid state");
    }
    r->audio = true;
    r->state = State::SourceSet;
}

void setVideoSource(JNIEnv* env, jobject thiz, jint) {
    Recorder* r = need(env, thiz);
    if (!r) return;
    std::lock_guard<std::mutex> l(r->m);
    if (r->state != State::Initial && r->state != State::SourceSet) {
        return illegalState(env, "setVideoSource called in an invalid state");
    }
    r->video = true;
    r->state = State::SourceSet;
}

void setOutputFormat(JNIEnv* env, jobject thiz, jint format) {
    Recorder* r = need(env, thiz);
    if (!r) return;
    std::lock_guard<std::mutex> l(r->m);
    if (r->state != State::SourceSet) {
        return illegalState(env, "setOutputFormat called in an invalid state");
    }
    r->cfg.output_format = uint32_t(format);
    r->state = State::FormatSet;
}

void setAudioEncoder(JNIEnv* env, jobject thiz, jint encoder) {
    Recorder* r = need(env, thiz);
    if (!r) return;
    std::lock_guard<std::mutex> l(r->m);
    if (r->state != State::FormatSet) {
        return illegalState(env, "setAudioEncoder called in an invalid state");
    }
    r->cfg.audio_encoder = uint32_t(encoder);
}

void setVideoEncoder(JNIEnv* env, jobject thiz, jint) {
    Recorder* r = need(env, thiz);
    if (!r) return;
    std::lock_guard<std::mutex> l(r->m);
    if (r->state != State::FormatSet) {
        return illegalState(env, "setVideoEncoder called in an invalid state");
    }
}

void setVideoIgnored(JNIEnv* env, jobject thiz, jint, jint) {
    need(env, thiz);
}

void setVideoFrameRate(JNIEnv* env, jobject thiz, jint) {
    need(env, thiz);
}

// "key=value" parameters (MediaRecorder's Java setters send them).
void setParameter(JNIEnv* env, jobject thiz, jstring params) {
    Recorder* r = need(env, thiz);
    if (!r) return;
    if (!params) {
        jniThrowException(env, "java/lang/IllegalArgumentException", "no parameters");
        return;
    }
    const char* s = env->GetStringUTFChars(params, nullptr);
    if (!s) return;
    std::string all(s);
    env->ReleaseStringUTFChars(params, s);
    std::lock_guard<std::mutex> l(r->m);
    size_t at = 0;
    while (at <= all.size()) {
        size_t end = all.find(';', at);
        if (end == std::string::npos) end = all.size();
        std::string kv = all.substr(at, end - at);
        at = end + 1;
        size_t eq = kv.find('=');
        if (eq == std::string::npos) continue;
        std::string key = kv.substr(0, eq);
        long long v = strtoll(kv.c_str() + eq + 1, nullptr, 10);
        if (key == "audio-param-sampling-rate") {
            r->cfg.sample_rate = v > 0 ? uint32_t(v) : 0;
        } else if (key == "audio-param-number-of-channels") {
            r->cfg.channels = v > 0 ? uint32_t(v) : 0;
        } else if (key == "audio-param-encoding-bitrate") {
            r->cfg.bit_rate = v > 0 ? uint32_t(v) : 0;
        } else if (key == "max-duration") {
            r->cfg.max_duration_ms = v;
        } else if (key == "max-filesize") {
            r->cfg.max_file_bytes = v;
        }
        // Video, location, time lapse and other keys: nothing records them.
    }
}

void setMaxDuration(JNIEnv* env, jobject thiz, jint ms) {
    Recorder* r = need(env, thiz);
    if (!r) return;
    std::lock_guard<std::mutex> l(r->m);
    r->cfg.max_duration_ms = ms;
}

void setMaxFileSize(JNIEnv* env, jobject thiz, jlong bytes) {
    Recorder* r = need(env, thiz);
    if (!r) return;
    std::lock_guard<std::mutex> l(r->m);
    r->cfg.max_file_bytes = bytes;
}

jfieldID gDescriptor;  // FileDescriptor.descriptor

void setOutputFile(JNIEnv* env, jobject thiz, jobject fileDescriptor) {
    Recorder* r = need(env, thiz);
    if (!r) return;
    if (!fileDescriptor) {
        jniThrowException(env, "java/lang/IllegalArgumentException", "no file descriptor");
        return;
    }
    int fd = env->GetIntField(fileDescriptor, gDescriptor);
    int copy = fd >= 0 ? fcntl(fd, F_DUPFD_CLOEXEC, 0) : -1;
    if (copy < 0) {
        jniThrowException(env, "java/io/IOException", "invalid file descriptor");
        return;
    }
    std::lock_guard<std::mutex> l(r->m);
    if (r->fd >= 0) close(r->fd);
    r->fd = copy;
}

void setNextOutputFile(JNIEnv* env, jobject thiz, jobject) {
    // Only one file per recording: as Android without a next file.
    if (need(env, thiz)) illegalState(env, "setNextOutputFile is not supported");
}

void prepare(JNIEnv* env, jobject thiz) {
    Recorder* r = need(env, thiz);
    if (!r) return;
    std::lock_guard<std::mutex> l(r->m);
    if (r->state != State::FormatSet || r->fd < 0) {
        return illegalState(env, "prepare called in an invalid state");
    }
    if (r->video) {
        __android_log_print(ANDROID_LOG_WARN, kTag, "video recording is not supported");
        jniThrowException(env, "java/io/IOException", "prepare failed: no video recording");
        return;
    }
    if (!r->audio) return illegalState(env, "no audio source");
    if (!andruna_recorder_available()) {
        jniThrowException(env, "java/io/IOException", "prepare failed: no recorder");
        return;
    }
    andruna_recorder_info info{};
    info.size = sizeof(info);
    uint64_t h = 0;
    int32_t e = andruna_recorder_prepare(&r->cfg, &info, &h);
    if (e == -EACCES) {
        __android_log_print(ANDROID_LOG_WARN, kTag,
                            "cannot record: RECORD_AUDIO not granted or the microphone is off");
        jniThrowException(env, "java/lang/RuntimeException", "setAudioSource failed.");
        return;
    }
    if (e != 0) {
        __android_log_print(ANDROID_LOG_WARN, kTag, "prepare failed (error %d%s)", e,
                            e == -ENODEV       ? ": no microphone"
                            : e == -EOPNOTSUPP ? ": no encoder for this format"
                                               : "");
        jniThrowException(env, "java/io/IOException", "prepare failed.");
        return;
    }
    r->handle = h;
    r->state = State::Prepared;
}

void start(JNIEnv* env, jobject thiz) {
    Recorder* r = need(env, thiz);
    if (!r) return;
    std::lock_guard<std::mutex> l(r->m);
    if (r->state != State::Prepared) return illegalState(env, "start called in an invalid state");
    // Nothing of a longer file that was there before stays (a pipe has no
    // length).
    if (ftruncate(r->fd, 0) != 0 && errno != EINVAL && errno != ESPIPE) {
        __android_log_print(ANDROID_LOG_WARN, kTag, "cannot truncate the output file (%d)", errno);
    }
    if (andruna_recorder_start(r->handle) != 0) return illegalState(env, "start failed.");
    r->stopEvents = false;
    r->eventsRunning = pthread_create(&r->events, nullptr, eventMain, r) == 0;
    r->state = State::Recording;
}

void pauseRec(JNIEnv* env, jobject thiz) {
    Recorder* r = need(env, thiz);
    if (!r) return;
    std::lock_guard<std::mutex> l(r->m);
    if (r->state == State::Paused) return;
    if (r->state != State::Recording) return illegalState(env, "pause called in an invalid state");
    andruna_recorder_pause(r->handle);
    r->state = State::Paused;
}

void resumeRec(JNIEnv* env, jobject thiz) {
    Recorder* r = need(env, thiz);
    if (!r) return;
    std::lock_guard<std::mutex> l(r->m);
    if (r->state == State::Recording) return;
    if (r->state != State::Paused) return illegalState(env, "resume called in an invalid state");
    if (andruna_recorder_start(r->handle) != 0) return illegalState(env, "resume failed.");
    r->state = State::Recording;
}

void stop(JNIEnv* env, jobject thiz) {
    Recorder* r = need(env, thiz);
    if (!r) return;
    std::lock_guard<std::mutex> l(r->m);
    if (r->state != State::Recording && r->state != State::Paused) {
        return illegalState(env, "stop called in an invalid state");
    }
    stopEventThread(r);
    int32_t e = andruna_recorder_stop(r->handle, nullptr);
    writeOut(r);
    if (e == 0) e = -r->writeError;
    bool ok = e == 0;
    if (!ok) __android_log_print(ANDROID_LOG_WARN, kTag, "stop failed (error %d)", e);
    r->state = State::Initial;
    // As Android: after stop the recorder is back in its initial state.
    resetAll(r);
    if (!ok) jniThrowException(env, "java/lang/RuntimeException", "stop failed.");
}

jint getMaxAmplitude(JNIEnv* env, jobject thiz) {
    Recorder* r = need(env, thiz);
    if (!r) return 0;
    std::lock_guard<std::mutex> l(r->m);
    if (r->handle == 0) {
        illegalState(env, "getMaxAmplitude called in an invalid state");
        return 0;
    }
    int32_t v = andruna_recorder_max_amplitude(r->handle);
    return v > 0 ? v : 0;
}

jobject getSurface(JNIEnv* env, jobject thiz) {
    if (need(env, thiz)) illegalState(env, "no video source");
    return nullptr;
}

void setInputSurface(JNIEnv* env, jobject thiz, jobject) {
    if (need(env, thiz)) {
        jniThrowException(env, "java/lang/IllegalArgumentException", "no video recording");
    }
}

void setCamera(JNIEnv* env, jobject thiz, jobject) {
    need(env, thiz);
}

jobject getMetrics(JNIEnv* env, jobject) {
    jclass c = env->FindClass("android/os/PersistableBundle");
    if (!c) return nullptr;
    jmethodID ctor = env->GetMethodID(c, "<init>", "()V");
    return ctor ? env->NewObject(c, ctor) : nullptr;
}

jboolean setInputDevice(JNIEnv* env, jobject thiz, jint id) {
    // Only the default input (as the capture follows it).
    return need(env, thiz) && id == 0 ? JNI_TRUE : JNI_FALSE;
}

jint routedDeviceId(JNIEnv* env, jobject thiz) {
    need(env, thiz);
    return 0;
}

jintArray routedDeviceIds(JNIEnv* env, jobject thiz) {
    need(env, thiz);
    return env->NewIntArray(0);
}

void enableDeviceCallback(JNIEnv*, jobject, jboolean) {}

jint activeMicrophones(JNIEnv* env, jobject thiz, jobject) {
    // No microphone characteristics are known: the list stays empty.
    return need(env, thiz) ? 0 : -1;
}

jint portId(JNIEnv* env, jobject thiz) {
    Recorder* r = need(env, thiz);
    return r ? jint(r->handle & 0x7fffffff) : 0;
}

jint micDirection(JNIEnv* env, jobject thiz, jint) {
    need(env, thiz);
    return -38;  // INVALID_OPERATION: Windows has no microphone direction
}

jint micZoom(JNIEnv* env, jobject thiz, jfloat) {
    need(env, thiz);
    return -38;
}

void setLogSessionId(JNIEnv*, jobject, jstring) {}

void setPrivacySensitive(JNIEnv*, jobject, jboolean) {}

jboolean isPrivacySensitive(JNIEnv*, jobject) {
    return JNI_FALSE;
}

jobject activeRecordingConfiguration(JNIEnv*, jobject) {
    return nullptr;
}

#define M(name, sig, fn) {name, sig, reinterpret_cast<void*>(fn)}

// Signatures of the framework's MediaRecorder; a method the framework jar
// does not have (or declares in Java) is logged and left out, so several
// forms of the same method can be listed.
const JNINativeMethod kMethods[] = {
        M("native_init", "()V", nativeInit),
        M("native_setup", "(Ljava/lang/Object;Ljava/lang/String;Landroid/os/Parcel;)V",
          nativeSetup),
        M("native_setup", "(Ljava/lang/Object;Ljava/lang/String;Ljava/lang/String;)V",
          nativeSetupStrings),
        M("native_finalize", "()V", nativeRelease),
        M("native_release", "()V", nativeRelease),
        M("release", "()V", nativeRelease),
        M("native_reset", "()V", nativeReset),
        M("setAudioSource", "(I)V", setAudioSource),
        M("setVideoSource", "(I)V", setVideoSource),
        M("setOutputFormat", "(I)V", setOutputFormat),
        M("setAudioEncoder", "(I)V", setAudioEncoder),
        M("setVideoEncoder", "(I)V", setVideoEncoder),
        M("setVideoSize", "(II)V", setVideoIgnored),
        M("setVideoFrameRate", "(I)V", setVideoFrameRate),
        M("setParameter", "(Ljava/lang/String;)V", setParameter),
        M("setMaxDuration", "(I)V", setMaxDuration),
        M("setMaxFileSize", "(J)V", setMaxFileSize),
        M("_setOutputFile", "(Ljava/io/FileDescriptor;)V", setOutputFile),
        M("_setNextOutputFile", "(Ljava/io/FileDescriptor;)V", setNextOutputFile),
        M("_prepare", "()V", prepare),
        M("start", "()V", start),
        M("pause", "()V", pauseRec),
        M("resume", "()V", resumeRec),
        M("stop", "()V", stop),
        M("getMaxAmplitude", "()I", getMaxAmplitude),
        M("getSurface", "()Landroid/view/Surface;", getSurface),
        M("native_setInputSurface", "(Landroid/view/Surface;)V", setInputSurface),
        M("setCamera", "(Landroid/hardware/Camera;)V", setCamera),
        M("native_getMetrics", "()Landroid/os/PersistableBundle;", getMetrics),
        M("native_setInputDevice", "(I)Z", setInputDevice),
        M("native_getRoutedDeviceId", "()I", routedDeviceId),
        M("native_getRoutedDeviceIds", "()[I", routedDeviceIds),
        M("native_enableDeviceCallback", "(Z)V", enableDeviceCallback),
        M("native_getActiveMicrophones", "(Ljava/util/ArrayList;)I", activeMicrophones),
        M("native_getActiveRecordingConfiguration",
          "()Landroid/media/AudioRecordingConfiguration;", activeRecordingConfiguration),
        M("native_getPortId", "()I", portId),
        M("native_setPreferredMicrophoneDirection", "(I)I", micDirection),
        M("native_setPreferredMicrophoneFieldDimension", "(F)I", micZoom),
        M("native_setLogSessionId", "(Ljava/lang/String;)V", setLogSessionId),
        M("setPrivacySensitive", "(Z)V", setPrivacySensitive),
        M("isPrivacySensitive", "()Z", isPrivacySensitive),
        M("native_setPrivacySensitive", "(Z)V", setPrivacySensitive),
        M("native_isPrivacySensitive", "()Z", isPrivacySensitive),
};

#undef M

}  // namespace

int registerMediaRecorder(JNIEnv* env) {
    jclass cls = env->FindClass("android/media/MediaRecorder");
    jclass fdClass = env->FindClass("java/io/FileDescriptor");
    if (!cls || !fdClass) {
        env->ExceptionClear();
        return -1;
    }
    for (const JNINativeMethod& m : kMethods) {
        if (env->RegisterNatives(cls, &m, 1) < 0) {
            env->ExceptionClear();
            __android_log_print(ANDROID_LOG_DEBUG, kTag, "%s%s not registered", m.name,
                                m.signature);
        }
    }
    gContext = env->GetFieldID(cls, "mNativeContext", "J");
    gDescriptor = env->GetFieldID(fdClass, "descriptor", "I");
    gPost = env->GetStaticMethodID(cls, "postEventFromNative",
                                   "(Ljava/lang/Object;IIILjava/lang/Object;)V");
    if (!gContext || !gDescriptor || !gPost) {
        env->ExceptionClear();
        __android_log_print(ANDROID_LOG_ERROR, kTag, "MediaRecorder's fields changed");
        return -1;
    }
    gClass = static_cast<jclass>(env->NewGlobalRef(cls));
    env->DeleteLocalRef(cls);
    env->DeleteLocalRef(fdClass);
    return 0;
}

}  // namespace andruna_media
