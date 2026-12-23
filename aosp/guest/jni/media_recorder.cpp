// Andruna: android.media.MediaRecorder's natives (ADR 0176, ADR 0259), on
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
// Video (MPEG_4 or THREE_GPP, with or without sound):
//   setVideoSource      SURFACE: pictures drawn into getSurface(), or into
//                       a persistent surface given with setInputSurface;
//                       CAMERA: those of the android.hardware.Camera given
//                       with setCamera, its preview scaled and cropped
//   setVideoEncoder     H264 (or DEFAULT), HEVC when the PC has an encoder
//   setVideoSize, setVideoFrameRate, video-param-encoding-bitrate,
//   -i-frames-interval, -rotation-angle-degrees, param-geotag-*
//   setPreviewDisplay   with CAMERA: the preview start() shows when the
//                       camera has none
// Anything else, and time lapse (setCaptureRate), fails in prepare with
// IOException.

#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <jni.h>
#include <nativehelper/JNIHelp.h>
#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#include <android/log.h>

#include <atomic>
#include <memory>
#include <mutex>
#include <string>
#include <vector>

#include "andruna_camera_record.h"
#include "andruna_recorder.h"
#include "input_surface.h"
#include "media_common.h"
#include "native_held.h"

namespace andruna_media {
namespace {

constexpr const char* kTag = "MediaRecorder-JNI";
constexpr jint MEDIA_RECORDER_EVENT_ERROR = 1;
constexpr jint MEDIA_RECORDER_EVENT_INFO = 2;
constexpr jint MEDIA_RECORDER_ERROR_UNKNOWN = 1;

constexpr jint VIDEO_SOURCE_DEFAULT = 0;
constexpr jint VIDEO_SOURCE_CAMERA = 1;
constexpr jint VIDEO_SOURCE_SURFACE = 2;
constexpr int32_t COLOR_FormatSurface = 0x7F000789;
// How long stop waits for the last pictures of the encoder.
constexpr int kDrainMs = 10000;

// What setVideo* and the video parameters ask for; the defaults are
// StagefrightRecorder's.
struct Video {
    jint source = VIDEO_SOURCE_DEFAULT;
    jint encoder = 0;
    int32_t width = 176, height = 144;
    int32_t frameRate = 0;
    int32_t bitRate = 192000;
    int32_t keyInterval = 1;
    bool latitude = false, longitude = false;
    bool timeLapse = false;
};

// Failed: start failed, and only reset and release go on from there.
enum class State { Initial, SourceSet, FormatSet, Prepared, Recording, Paused, Failed };

struct Recorder {
    std::mutex m;
    State state = State::Initial;
    bool released = false;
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

    Video wants;
    std::shared_ptr<InputSurface> persistent;  // setInputSurface's
    jobject camera = nullptr;                  // global: setCamera's
    jobject preview = nullptr;                 // global: setPreviewDisplay's
    // From prepare on.
    uint64_t encoder = 0;
    std::shared_ptr<InputSurface> input;
    pthread_t drain{};
    bool drainRunning = false;
    std::atomic<int64_t> drainUntilMs{0};  // 0: as long as it takes
    std::atomic<int32_t> videoError{0};
    bool cameraRuns = false;
    int64_t startUs = 0;  // when the recording began, later by its pauses
    int64_t pausedUs = 0;
};

jfieldID gContext;  // MediaRecorder.mNativeContext
jclass gClass;
jmethodID gPost;  // MediaRecorder.postEventFromNative

// A MediaRecorder's Recorder, locked: another thread may release it at any
// time, and then only the one that waits here still has it. Null, with an
// exception, once it was released.
class Use {
public:
    Use(JNIEnv* env, jobject thiz) : mHeld(andruna::heldOf<Recorder>(env, thiz, gContext)) {
        if (mHeld) {
            mLock = std::unique_lock<std::mutex>(mHeld->m);
            if (!mHeld->released) return;
        }
        jniThrowException(env, "java/lang/IllegalStateException", "released");
        mGone = true;
    }

    Recorder* get() const { return mGone ? nullptr : mHeld.get(); }

private:
    andruna::Held<Recorder> mHeld;
    std::unique_lock<std::mutex> mLock;  // given up before mHeld
    bool mGone = false;
};

void illegalState(JNIEnv* env, const char* what) {
    jniThrowException(env, "java/lang/IllegalStateException", what);
}

void resetConfig(Recorder* r) {
    r->cfg = andruna_recorder_config{};
    r->cfg.size = sizeof(r->cfg);
}

int64_t nowUs() {
    timespec t{};
    clock_gettime(CLOCK_MONOTONIC, &t);
    return int64_t(t.tv_sec) * 1000000 + t.tv_nsec / 1000;
}

// The legacy camera's recording (jni/camera_legacy.cpp).
andruna_camera_record_fn cameraRecord() {
    static const auto fn = [] {
        void* lib = dlopen("libandroid_runtime.so", RTLD_NOW | RTLD_NOLOAD);
        return reinterpret_cast<andruna_camera_record_fn>(
                lib != nullptr ? dlsym(lib, "andruna_camera_record") : nullptr);
    }();
    return fn;
}

void dropRef(JNIEnv* env, jobject* o) {
    if (*o != nullptr) env->DeleteGlobalRef(*o);
    *o = nullptr;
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
        if (e == 0 && !failed && (r->writeError != 0 || r->videoError.load() != 0)) {
            failed = true;
            e = r->writeError != 0 ? -r->writeError : r->videoError.load();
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

// The encoder's output, until its end.
void* drainMain(void* p) {
    auto* r = static_cast<Recorder*>(p);
    std::vector<uint8_t> buf(256 * 1024);
    for (;;) {
        const int64_t until = r->drainUntilMs.load();
        if (until != 0 && nowUs() / 1000 > until) {
            r->videoError = -ETIMEDOUT;
            break;
        }
        andruna_codec_buffer b{};
        b.size = sizeof b;
        int32_t n = andruna_codec_dequeue(r->encoder, buf.data(), uint32_t(buf.size()), 100000, &b);
        if (n == -ENOSPC && b.bytes > buf.size()) {
            buf.resize(b.bytes);
            continue;
        }
        if (n == ANDRUNA_CODEC_NONE) continue;
        if (n == ANDRUNA_CODEC_FORMAT_CHANGED) {
            int32_t len = andruna_codec_format(r->encoder, 0, nullptr, 0);
            std::vector<uint8_t> f(size_t(len > 0 ? len : 0));
            andruna_codec_format(r->encoder, 0, f.data(), uint32_t(f.size()));
            n = andruna_recorder_video_format(r->handle, f.data(), uint32_t(f.size()));
        } else if (n == ANDRUNA_CODEC_BUFFER) {
            n = andruna_recorder_video(r->handle, buf.data(), b.bytes, b.time_us, b.flags);
            if (n == 0 && (b.flags & ANDRUNA_CODEC_FLAG_END_OF_STREAM) != 0) break;
        }
        if (n < 0) {
            r->videoError = n;
            break;
        }
    }
    return nullptr;
}

// No picture comes any more; those that came are in the host's recorder.
void endPictures(JNIEnv* env, Recorder* r) {
    if (r->cameraRuns) {
        cameraRecord()(env, r->camera, nullptr, nullptr, 0, 0);
        r->cameraRuns = false;
    }
    if (!r->drainRunning) return;
    r->input->endOfStream();
    r->drainUntilMs = nowUs() / 1000 + kDrainMs;
    pthread_join(r->drain, nullptr);
    r->drainRunning = false;
}

void closeVideo(Recorder* r) {
    if (r->input) r->input->detach();
    r->input.reset();
    if (r->encoder != 0) andruna_codec_close(r->encoder);
    r->encoder = 0;
    r->drainUntilMs = 0;
    r->videoError = 0;
}

// The encoder and its input surface; 0 or a negative errno.
int32_t openVideo(Recorder* r) {
    const Video& v = r->wants;
    const char* mime = v.encoder == 0 || v.encoder == 2 ? "video/avc"
                       : v.encoder == 5                 ? "video/hevc"
                                                        : nullptr;
    if (mime == nullptr || v.timeLapse || !andruna_codec_available() ||
        andruna_recorder_video == nullptr) {
        return -EOPNOTSUPP;
    }
    int32_t e = andruna_codec_create(mime, ANDRUNA_CODEC_ENCODER, &r->encoder);
    if (e != 0) return e;
    Bytes f;
    putString(f, "mime", mime);
    putInt(f, "width", v.width);
    putInt(f, "height", v.height);
    putInt(f, "bitrate", v.bitRate);
    putInt(f, "frame-rate", v.frameRate > 0 ? v.frameRate : 30);
    putInt(f, "i-frame-interval", v.keyInterval);
    putInt(f, "color-format", COLOR_FormatSurface);
    e = andruna_codec_configure(r->encoder, f.data(), uint32_t(f.size()));
    if (e != 0) return e;
    const int32_t n = andruna_codec_format(r->encoder, 1, nullptr, 0);
    Bytes in(size_t(n > 0 ? n : 0));
    andruna_codec_format(r->encoder, 1, in.data(), uint32_t(in.size()));
    r->input = r->persistent ? r->persistent : InputSurface::create(v.width, v.height);
    if (!r->input) return -EOPNOTSUPP;
    r->input->attach(r->encoder, InputSurface::layoutOf(in));
    // Pictures before start are taken, so that no producer waits, and
    // left out.
    r->input->suspend(true);
    r->input->run(true);
    return 0;
}

// Closes the host recorder. The file of a recording not stopped ends, as
// Android's reset and release do.
void closeHost(JNIEnv* env, Recorder* r) {
    endPictures(env, r);
    if (r->handle == 0) return closeVideo(r);
    stopEventThread(r);
    if (r->state == State::Recording || r->state == State::Paused) {
        andruna_recorder_stop(r->handle, nullptr);
        writeOut(r);
    }
    closeVideo(r);
    andruna_recorder_close(r->handle);
    r->handle = 0;
}

void resetAll(JNIEnv* env, Recorder* r) {
    closeHost(env, r);
    r->wants = Video{};
    r->persistent.reset();
    dropRef(env, &r->camera);
    dropRef(env, &r->preview);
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
    auto r = std::make_shared<Recorder>();
    resetConfig(r.get());
    r->weakRef = env->NewGlobalRef(weakThis);
    andruna::setHeld(env, thiz, gContext, std::move(r));
}

void nativeRelease(JNIEnv* env, jobject thiz) {
    const auto held = andruna::takeHeld<Recorder>(env, thiz, gContext);
    Recorder* r = held.get();
    if (!r) return;
    std::lock_guard<std::mutex> l(r->m);
    resetAll(env, r);
    dropRef(env, &r->weakRef);
    r->released = true;
}

void nativeReset(JNIEnv* env, jobject thiz) {
    const Use use(env, thiz);
    Recorder* r = use.get();
    if (!r) return;
    resetAll(env, r);
}

void setAudioSource(JNIEnv* env, jobject thiz, jint) {
    const Use use(env, thiz);
    Recorder* r = use.get();
    if (!r) return;
    if (r->state != State::Initial && r->state != State::SourceSet) {
        return illegalState(env, "setAudioSource called in an invalid state");
    }
    r->audio = true;
    r->state = State::SourceSet;
}

void setVideoSource(JNIEnv* env, jobject thiz, jint source) {
    const Use use(env, thiz);
    Recorder* r = use.get();
    if (!r) return;
    if (r->state != State::Initial && r->state != State::SourceSet) {
        return illegalState(env, "setVideoSource called in an invalid state");
    }
    if (source < VIDEO_SOURCE_DEFAULT || source > VIDEO_SOURCE_SURFACE) {
        jniThrowException(env, "java/lang/RuntimeException", "setVideoSource failed.");
        return;
    }
    r->video = true;
    r->wants.source = source;
    r->state = State::SourceSet;
}

void setOutputFormat(JNIEnv* env, jobject thiz, jint format) {
    const Use use(env, thiz);
    Recorder* r = use.get();
    if (!r) return;
    if (r->state != State::SourceSet) {
        return illegalState(env, "setOutputFormat called in an invalid state");
    }
    r->cfg.output_format = uint32_t(format);
    r->state = State::FormatSet;
}

void setAudioEncoder(JNIEnv* env, jobject thiz, jint encoder) {
    const Use use(env, thiz);
    Recorder* r = use.get();
    if (!r) return;
    if (r->state != State::FormatSet) {
        return illegalState(env, "setAudioEncoder called in an invalid state");
    }
    r->cfg.audio_encoder = uint32_t(encoder);
}

void setVideoEncoder(JNIEnv* env, jobject thiz, jint encoder) {
    const Use use(env, thiz);
    Recorder* r = use.get();
    if (!r) return;
    if (r->state != State::FormatSet) {
        return illegalState(env, "setVideoEncoder called in an invalid state");
    }
    r->wants.encoder = encoder;
}

void setVideoSize(JNIEnv* env, jobject thiz, jint width, jint height) {
    const Use use(env, thiz);
    Recorder* r = use.get();
    if (!r) return;
    if (r->state != State::FormatSet) {
        return illegalState(env, "setVideoSize called in an invalid state");
    }
    if (width <= 0 || height <= 0) {
        jniThrowException(env, "java/lang/RuntimeException", "setVideoSize failed.");
        return;
    }
    r->wants.width = width;
    r->wants.height = height;
}

void setVideoFrameRate(JNIEnv* env, jobject thiz, jint rate) {
    const Use use(env, thiz);
    Recorder* r = use.get();
    if (!r) return;
    if (r->state != State::FormatSet) {
        return illegalState(env, "setVideoFrameRate called in an invalid state");
    }
    if (rate <= 0 || rate > 240) {
        jniThrowException(env, "java/lang/RuntimeException", "setVideoFrameRate failed.");
        return;
    }
    r->wants.frameRate = rate;
}

// "key=value" parameters (MediaRecorder's Java setters send them).
void setParameter(JNIEnv* env, jobject thiz, jstring params) {
    const Use use(env, thiz);
    Recorder* r = use.get();
    if (!r) return;
    if (!params) {
        jniThrowException(env, "java/lang/IllegalArgumentException", "no parameters");
        return;
    }
    const char* s = env->GetStringUTFChars(params, nullptr);
    if (!s) return;
    std::string all(s);
    env->ReleaseStringUTFChars(params, s);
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
        } else if (key == "video-param-encoding-bitrate") {
            if (v > 0) r->wants.bitRate = int32_t(v);
        } else if (key == "video-param-i-frames-interval") {
            r->wants.keyInterval = int32_t(v);
        } else if (key == "video-param-rotation-angle-degrees") {
            r->cfg.rotation = int32_t(v);
        } else if (key == "param-geotag-latitude") {
            r->cfg.latitude = int32_t(v);
            r->wants.latitude = true;
        } else if (key == "param-geotag-longitude") {
            r->cfg.longitude = int32_t(v);
            r->wants.longitude = true;
        } else if (key == "time-lapse-enable") {
            r->wants.timeLapse = v != 0;
        }
        // The encoder's profile and level and other keys are not used.
    }
}

void setMaxDuration(JNIEnv* env, jobject thiz, jint ms) {
    const Use use(env, thiz);
    Recorder* r = use.get();
    if (!r) return;
    r->cfg.max_duration_ms = ms;
}

void setMaxFileSize(JNIEnv* env, jobject thiz, jlong bytes) {
    const Use use(env, thiz);
    Recorder* r = use.get();
    if (!r) return;
    r->cfg.max_file_bytes = bytes;
}

jfieldID gDescriptor;  // FileDescriptor.descriptor
jfieldID gSurface;     // MediaRecorder.mSurface

void setOutputFile(JNIEnv* env, jobject thiz, jobject fileDescriptor) {
    const Use use(env, thiz);
    Recorder* r = use.get();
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
    if (r->fd >= 0) close(r->fd);
    r->fd = copy;
}

void setNextOutputFile(JNIEnv* env, jobject thiz, jobject) {
    // Only one file per recording: as Android without a next file.
    if (Use(env, thiz).get()) illegalState(env, "setNextOutputFile is not supported");
}

void prepare(JNIEnv* env, jobject thiz) {
    const Use use(env, thiz);
    Recorder* r = use.get();
    if (!r) return;
    if (r->state != State::FormatSet || r->fd < 0) {
        return illegalState(env, "prepare called in an invalid state");
    }
    if (!r->audio && !r->video) return illegalState(env, "no source");
    const bool camera = r->video && r->wants.source != VIDEO_SOURCE_SURFACE;
    if (camera && (r->camera == nullptr || cameraRecord() == nullptr)) {
        __android_log_print(ANDROID_LOG_WARN, kTag, "no camera was given with setCamera");
        jniThrowException(env, "java/io/IOException", "prepare failed: no camera");
        return;
    }
    if (!andruna_recorder_available()) {
        jniThrowException(env, "java/io/IOException", "prepare failed: no recorder");
        return;
    }
    andruna_recorder_info info{};
    info.size = sizeof(info);
    uint64_t h = 0;
    int32_t e = r->video ? openVideo(r) : 0;
    if (e != 0) {
        closeVideo(r);
        __android_log_print(ANDROID_LOG_WARN, kTag, "no video encoder for %dx%d, format %d (%d)",
                            r->wants.width, r->wants.height, r->wants.encoder, e);
        jniThrowException(env, "java/io/IOException", "prepare failed.");
        return;
    }
    r->cfg.video = r->video;
    r->cfg.silent = !r->audio;
    r->cfg.has_location = r->wants.latitude && r->wants.longitude;
    if (camera) {
        dropRef(env, &r->preview);
        jobject s = env->GetObjectField(thiz, gSurface);
        if (s != nullptr) {
            r->preview = env->NewGlobalRef(s);
            env->DeleteLocalRef(s);
        }
    }
    e = andruna_recorder_prepare(&r->cfg, &info, &h);
    if (e != 0) closeVideo(r);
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
    const Use use(env, thiz);
    Recorder* r = use.get();
    if (!r) return;
    if (r->state != State::Prepared) return illegalState(env, "start called in an invalid state");
    // Nothing of a longer file that was there before stays (a pipe has no
    // length).
    if (ftruncate(r->fd, 0) != 0 && errno != EINVAL && errno != ESPIPE) {
        __android_log_print(ANDROID_LOG_WARN, kTag, "cannot truncate the output file (%d)", errno);
    }
    if (r->video) {
        r->drainRunning = pthread_create(&r->drain, nullptr, drainMain, r) == 0;
        if (!r->drainRunning) return illegalState(env, "start failed.");
    }
    if (andruna_recorder_start(r->handle) != 0) {
        endPictures(env, r);
        r->state = State::Failed;
        return illegalState(env, "start failed.");
    }
    if (r->video) {
        r->startUs = nowUs();
        r->input->startAt(r->startUs);
        if (r->wants.source != VIDEO_SOURCE_SURFACE) {
            ANativeWindow* w = r->input->window();
            const int e = cameraRecord()(env, r->camera, r->preview, w, r->wants.width,
                                         r->wants.height);
            r->cameraRuns = e == 0;
            if (e != 0) {
                __android_log_print(ANDROID_LOG_WARN, kTag, "the camera does not record (%d)", e);
                andruna_recorder_pause(r->handle);
                endPictures(env, r);
                r->state = State::Failed;
                return illegalState(env, "start failed.");
            }
        }
    }
    r->stopEvents = false;
    r->eventsRunning = pthread_create(&r->events, nullptr, eventMain, r) == 0;
    r->state = State::Recording;
}

void pauseRec(JNIEnv* env, jobject thiz) {
    const Use use(env, thiz);
    Recorder* r = use.get();
    if (!r) return;
    if (r->state == State::Paused) return;
    if (r->state != State::Recording) return illegalState(env, "pause called in an invalid state");
    if (r->video) {
        r->pausedUs = nowUs();
        r->input->suspend(true);
    }
    andruna_recorder_pause(r->handle);
    r->state = State::Paused;
}

void resumeRec(JNIEnv* env, jobject thiz) {
    const Use use(env, thiz);
    Recorder* r = use.get();
    if (!r) return;
    if (r->state == State::Recording) return;
    if (r->state != State::Paused) return illegalState(env, "resume called in an invalid state");
    if (andruna_recorder_start(r->handle) != 0) return illegalState(env, "resume failed.");
    if (r->video) {
        r->startUs += nowUs() - r->pausedUs;
        r->input->startAt(r->startUs);
    }
    r->state = State::Recording;
}

void stop(JNIEnv* env, jobject thiz) {
    const Use use(env, thiz);
    Recorder* r = use.get();
    if (!r) return;
    if (r->state != State::Recording && r->state != State::Paused) {
        return illegalState(env, "stop called in an invalid state");
    }
    endPictures(env, r);
    stopEventThread(r);
    int32_t e = andruna_recorder_stop(r->handle, nullptr);
    writeOut(r);
    if (e == 0) e = -r->writeError;
    if (e == 0) e = r->videoError.load();
    bool ok = e == 0;
    if (!ok) __android_log_print(ANDROID_LOG_WARN, kTag, "stop failed (error %d)", e);
    r->state = State::Initial;
    // As Android: after stop the recorder is back in its initial state.
    resetAll(env, r);
    if (!ok) jniThrowException(env, "java/lang/RuntimeException", "stop failed.");
}

jint getMaxAmplitude(JNIEnv* env, jobject thiz) {
    const Use use(env, thiz);
    Recorder* r = use.get();
    if (!r) return 0;
    if (r->handle == 0) {
        illegalState(env, "getMaxAmplitude called in an invalid state");
        return 0;
    }
    int32_t v = andruna_recorder_max_amplitude(r->handle);
    return v > 0 ? v : 0;
}

jobject getSurface(JNIEnv* env, jobject thiz) {
    const Use use(env, thiz);
    Recorder* r = use.get();
    if (!r) return nullptr;
    // As Android: from prepare to stop, and not a persistent one.
    if (!r->input || r->persistent || r->wants.source != VIDEO_SOURCE_SURFACE) {
        illegalState(env, "failed to get surface");
        return nullptr;
    }
    return r->input->object(env);
}

void setInputSurface(JNIEnv* env, jobject thiz, jobject surface) {
    const Use use(env, thiz);
    Recorder* r = use.get();
    if (!r) return;
    std::shared_ptr<InputSurface> s = persistentInputSurface(env, surface);
    if (!s) {
        jniThrowException(env, "java/lang/IllegalArgumentException", "not a PersistentSurface");
        return;
    }
    if (r->handle != 0) return illegalState(env, "setInputSurface called after prepare");
    r->persistent = std::move(s);
}

void setCamera(JNIEnv* env, jobject thiz, jobject camera) {
    const Use use(env, thiz);
    Recorder* r = use.get();
    if (!r) return;
    if (r->handle != 0) return illegalState(env, "setCamera called after prepare");
    dropRef(env, &r->camera);
    if (camera != nullptr) r->camera = env->NewGlobalRef(camera);
}

jobject getMetrics(JNIEnv* env, jobject) {
    jclass c = env->FindClass("android/os/PersistableBundle");
    if (!c) return nullptr;
    jmethodID ctor = env->GetMethodID(c, "<init>", "()V");
    return ctor ? env->NewObject(c, ctor) : nullptr;
}

jboolean setInputDevice(JNIEnv* env, jobject thiz, jint id) {
    // Only the default input (as the capture follows it).
    return Use(env, thiz).get() && id == 0 ? JNI_TRUE : JNI_FALSE;
}

jint routedDeviceId(JNIEnv* env, jobject thiz) {
    const Use use(env, thiz);
    return 0;
}

jintArray routedDeviceIds(JNIEnv* env, jobject thiz) {
    const Use use(env, thiz);
    return env->NewIntArray(0);
}

void enableDeviceCallback(JNIEnv*, jobject, jboolean) {}

jint activeMicrophones(JNIEnv* env, jobject thiz, jobject) {
    // No microphone characteristics are known: the list stays empty.
    return Use(env, thiz).get() ? 0 : -1;
}

jint portId(JNIEnv* env, jobject thiz) {
    const Use use(env, thiz);
    return use.get() ? jint(use.get()->handle & 0x7fffffff) : 0;
}

jint micDirection(JNIEnv* env, jobject thiz, jint) {
    const Use use(env, thiz);
    return -38;  // INVALID_OPERATION: Windows has no microphone direction
}

jint micZoom(JNIEnv* env, jobject thiz, jfloat) {
    const Use use(env, thiz);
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
        M("native_finalize", "()V", nativeRelease),
        M("native_release", "()V", nativeRelease),
        M("native_reset", "()V", nativeReset),
        M("setAudioSource", "(I)V", setAudioSource),
        M("setVideoSource", "(I)V", setVideoSource),
        M("setOutputFormat", "(I)V", setOutputFormat),
        M("setAudioEncoder", "(I)V", setAudioEncoder),
        M("setVideoEncoder", "(I)V", setVideoEncoder),
        M("setVideoSize", "(II)V", setVideoSize),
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
    gSurface = env->GetFieldID(cls, "mSurface", "Landroid/view/Surface;");
    if (!gContext || !gDescriptor || !gPost || !gSurface) {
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
