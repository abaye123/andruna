// Andruna: the audio natives of libandroid_runtime on the host's
// WASAPI streams (ADR 0114; the host interface is
// aosp/guest/media/andruna_audio.h, implemented by andruna-media).
//
// Registered after audio_none.cpp's natives, and only when the host
// provides the audio functions: these replace the "no audio output"
// answers of the classes below; everything else keeps audio_none.cpp's.
//
//   AudioTrack             streaming and static tracks, each one WASAPI
//                          shared-mode stream: write (blocking and not),
//                          play, pause, stop (streaming: plays what is
//                          queued), flush, volume, buffer size, position,
//                          timestamps, underruns, marker and periodic
//                          position events, routing (the default output;
//                          routing change events), static loops. Not
//                          supported (an error, as for an output that
//                          cannot do it): playback rate and parameters
//                          other than the track's own, volume shapers, aux
//                          effects, presentations, dual mono, audio
//                          description, offload, direct and encoded
//                          formats.
//   AudioSystem            the output's facts: the primary output's rate
//                          and period, latency, audio session ids, the
//                          endpoints as device ports (no patches), device
//                          connection state, the default output's master
//                          volume and mute (read and set: the system
//                          server's audio service maps the media stream
//                          volume to them, ADR 0115), whether this process
//                          plays.
//   AudioPortEventHandler  a port list update when Windows' endpoints
//                          change (polled every second while registered).
//   ToneGenerator          DTMF and the common supervisory and
//                          proprietary tones on a track of its own.
//   AudioRecord            the default microphone, captured by sysd after
//                          the RECORD_AUDIO check (ADR 0134): blocking
//                          and non-blocking reads into arrays and direct
//                          buffers, start, stop, timestamps, the routed
//                          device, the minimum buffer size. Not supported:
//                          marker and periodic position events (the
//                          values are kept, no event is sent), a
//                          preferred device other than the default,
//                          microphone direction and zoom, shared capture
//                          history, the active microphones' details.

#include <errno.h>
#include <jni.h>
#include <math.h>
#include <nativehelper/JNIHelp.h>
#include <nativehelper/jni_macros.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#include <algorithm>
#include <atomic>
#include <memory>
#include <mutex>
#include <vector>

#include "andruna_audio.h"
#include "andruna_jni.h"
#include "native_held.h"

namespace {

constexpr const char* kTag = "AudioTrack-JNI";

// AudioSystem / AudioTrack error codes (android_media_AudioErrors.h).
constexpr jint SUCCESS = 0;
constexpr jint ERROR = -1;
constexpr jint ERROR_BAD_VALUE = -2;
constexpr jint ERROR_INVALID_OPERATION = -3;
constexpr jint ERROR_DEAD_OBJECT = -6;
constexpr jint ERROR_WOULD_BLOCK = -7;
// AudioTrack's native setup errors.
constexpr jint SETUP_INVALIDCHANNELMASK = -17;
constexpr jint SETUP_INVALIDFORMAT = -18;
constexpr jint SETUP_NATIVEINITFAILED = -20;

// AudioFormat encodings.
constexpr jint ENCODING_PCM_16BIT = 2;
constexpr jint ENCODING_PCM_8BIT = 3;
constexpr jint ENCODING_PCM_FLOAT = 4;
constexpr jint ENCODING_PCM_24BIT_PACKED = 21;
constexpr jint ENCODING_PCM_32BIT = 22;

// AudioTrack modes and events.
constexpr jint MODE_STATIC = 0;
constexpr jint NATIVE_EVENT_MARKER = 3;
constexpr jint NATIVE_EVENT_NEW_POS = 4;
constexpr jint NATIVE_EVENT_ROUTING_CHANGE = 1000;  // AudioSystem's
// AudioAttributes.FLAG_LOW_LATENCY; AUDIO_OUTPUT_FLAG_FAST.
constexpr jint FLAG_LOW_LATENCY = 0x100;
constexpr jint OUTPUT_FLAG_FAST = 0x4;

int64_t nowNs() {
    timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return int64_t(t.tv_sec) * 1000000000 + t.tv_nsec;
}

uint32_t hostEncoding(jint f) {
    switch (f) {
        case ENCODING_PCM_16BIT:
            return ANDRUNA_AUDIO_PCM_16;
        case ENCODING_PCM_8BIT:
            return ANDRUNA_AUDIO_PCM_8;
        case ENCODING_PCM_FLOAT:
            return ANDRUNA_AUDIO_PCM_FLOAT;
        case ENCODING_PCM_24BIT_PACKED:
            return ANDRUNA_AUDIO_PCM_24_PACKED;
        case ENCODING_PCM_32BIT:
            return ANDRUNA_AUDIO_PCM_32;
        default:
            return 0;
    }
}

int bytesPerSample(uint32_t e) {
    switch (e) {
        case ANDRUNA_AUDIO_PCM_8:
            return 1;
        case ANDRUNA_AUDIO_PCM_16:
            return 2;
        case ANDRUNA_AUDIO_PCM_24_PACKED:
            return 3;
        default:
            return 4;
    }
}

// The default output (its id, rate), or zeros.
struct Output {
    uint32_t id = 0;
    uint32_t rate = 0;
    uint32_t channels = 0;
};

Output defaultOutput() {
    andruna_audio_device d[16];
    int n = andruna_audio_devices(d, 16);
    Output o;
    for (int i = 0; i < n && i < 16; i++) {
        if (!d[i].input && d[i].is_default) {
            o.id = d[i].id;
            o.rate = d[i].sample_rate;
            o.channels = d[i].channels;
        }
    }
    return o;
}

std::atomic<int> gPlaying{0};
std::atomic<int> gSessionCounter{1};

jint newSessionId() {
    // AUDIO_UNIQUE_ID_USE_SESSION ids: (counter << 3) | 1, made distinct
    // between processes by the pid.
    int c = gSessionCounter.fetch_add(1);
    return jint(((uint32_t(getpid()) & 0xfff) << 16 | (uint32_t(c) & 0x1fff) << 3 | 1) & 0x7fffffff);
}

JavaVM* gVm = nullptr;

// A thread attached to the VM for the life of `body`.
struct Attached {
    JNIEnv* env = nullptr;
    explicit Attached(const char* name) {
        JavaVMAttachArgs a{JNI_VERSION_1_6, name, nullptr};
        if (gVm->AttachCurrentThread(&env, &a) != JNI_OK) env = nullptr;
    }
    ~Attached() {
        if (env) gVm->DetachCurrentThread();
    }
};

// ---- android.media.AudioTrack

struct Track {
    uint64_t h = 0;
    andruna_audio_info info{};
    jobject weakRef = nullptr;  // global: the WeakReference<AudioTrack>
    int frameBytes = 0;
    uint32_t encoding = 0;
    bool isStatic = false;
    bool lowLatency = false;
    bool counted = false;  // counted in gPlaying

    // Held while the track starts, stops or is released, not while data is
    // written: release ends a write that waits.
    std::mutex control;
    std::mutex mu;
    bool released = false;  // written with both held; no thread starts any more
    // Static tracks: the data at offset 0 and the loop.
    std::vector<uint8_t> staticData;
    uint32_t staticFrames = 0;
    uint32_t staticStart = 0;  // native_set_position
    uint32_t loopStart = 0, loopEnd = 0;
    int loopCount = 0;
    std::atomic<bool> feeding{false};
    pthread_t feeder{};
    bool feederJoinable = false;

    // Position base: getPlaybackHeadPosition is relative to it.
    uint64_t posBase = 0;
    int32_t startThreshold = 0;

    // Events.
    std::atomic<int32_t> marker{0};
    std::atomic<int32_t> period{0};
    std::atomic<bool> deviceCallback{false};
    std::atomic<bool> monitorRun{false};
    pthread_t monitor{};
    bool monitorJoinable = false;
};

jfieldID gTrackField;     // AudioTrack.mNativeTrackInJavaObj
jclass gTrackClass;       // global
jmethodID gTrackPost;     // AudioTrack.postEventFromNative
jfieldID gMasksCount;     // AudioFormat$ChannelMasks.mChannelCount
jfieldID gAttrFlags;      // AudioAttributes.mFlags

andruna::Held<Track> trackOf(JNIEnv* env, jobject thiz) {
    return andruna::heldOf<Track>(env, thiz, gTrackField);
}

struct andruna_audio_status statusOf(Track* t) {
    struct andruna_audio_status s{};
    s.size = sizeof(s);
    if (andruna_audio_status(t->h, &s) != 0) memset(&s, 0, sizeof(s));
    return s;
}

void post(JNIEnv* env, Track* t, jint what, jint arg1) {
    env->CallStaticVoidMethod(gTrackClass, gTrackPost, t->weakRef, what, arg1, 0, nullptr);
    if (env->ExceptionCheck()) env->ExceptionClear();
}

void* monitorMain(void* p) {
    Track* t = static_cast<Track*>(p);
    Attached a("AudioTrack events");
    if (!a.env) return nullptr;
    int32_t lastMarker = 0;
    bool markerDone = false;
    int64_t nextPeriod = -1;
    int32_t lastPeriod = 0;
    uint32_t device = t->info.device_id;
    while (t->monitorRun.load()) {
        struct andruna_audio_status s = statusOf(t);
        int64_t pos = int64_t(s.position - t->posBase);
        int32_t m = t->marker.load();
        if (m != lastMarker) {
            lastMarker = m;
            markerDone = false;
        }
        if (m > 0 && !markerDone && pos >= m) {
            markerDone = true;
            post(a.env, t, NATIVE_EVENT_MARKER, m);
        }
        int32_t per = t->period.load();
        if (per != lastPeriod) {
            lastPeriod = per;
            nextPeriod = per > 0 ? (pos / per + 1) * per : -1;
        }
        if (per > 0 && nextPeriod >= 0 && pos >= nextPeriod) {
            post(a.env, t, NATIVE_EVENT_NEW_POS, jint(pos));
            nextPeriod = (pos / per + 1) * per;
        }
        if (s.device_id != 0 && s.device_id != device) {
            device = s.device_id;
            if (t->deviceCallback.load()) post(a.env, t, NATIVE_EVENT_ROUTING_CHANGE, 0);
        }
        usleep(10000);
    }
    return nullptr;
}

void ensureMonitor(Track* t) {
    std::lock_guard<std::mutex> l(t->mu);
    if (t->monitorJoinable || t->released) return;
    t->monitorRun = true;
    if (pthread_create(&t->monitor, nullptr, monitorMain, t) == 0) {
        t->monitorJoinable = true;
    } else {
        t->monitorRun = false;
    }
}

// Static tracks: plays the data from `staticStart`, then the loop
// `loopCount` times (-1: until stopped), then drains.
void* feederMain(void* p) {
    Track* t = static_cast<Track*>(p);
    const uint8_t* d = t->staticData.data();
    auto put = [&](uint32_t from, uint32_t to) {
        while (from < to && t->feeding.load()) {
            int64_t n = andruna_audio_write(t->h, d + size_t(from) * t->frameBytes, to - from,
                                            50000000);
            if (n < 0) return false;
            from += uint32_t(n);
        }
        return t->feeding.load();
    };
    uint32_t end = t->staticFrames;
    if (t->loopCount != 0 && t->loopEnd > t->loopStart && t->loopEnd <= end) {
        if (!put(t->staticStart, t->loopEnd)) return nullptr;
        for (int i = 0; t->loopCount < 0 || i < t->loopCount; i++) {
            if (!put(t->loopStart, t->loopEnd)) return nullptr;
        }
        if (!put(t->loopEnd, end)) return nullptr;
    } else if (!put(t->staticStart, end)) {
        return nullptr;
    }
    if (t->feeding.load()) andruna_audio_stop(t->h);
    return nullptr;
}

void stopFeeder(Track* t) {
    t->feeding = false;
    if (t->feederJoinable) {
        pthread_join(t->feeder, nullptr);
        t->feederJoinable = false;
    }
}

void setCounted(Track* t, bool on) {
    if (t->counted != on) {
        t->counted = on;
        gPlaying.fetch_add(on ? 1 : -1);
    }
}

jboolean atDirectSupported(JNIEnv*, jclass, jint, jint, jobject, jint, jint, jint) {
    return JNI_FALSE;
}

jint atSetup(JNIEnv* env, jobject thiz, jobject weakThis, jobject attributes, jintArray jRate,
             jobject channelMasks, jint audioFormat, jint bufferBytes, jint mode,
             jintArray jSession, jobject, jlong nativeTrack, jboolean offload, jint, jobject,
             jstring, jstring) {
    if (nativeTrack != 0 || offload) {
        __android_log_print(ANDROID_LOG_WARN, kTag, "native-track and offload tracks are not supported");
        return SETUP_NATIVEINITFAILED;
    }
    uint32_t enc = hostEncoding(audioFormat);
    if (enc == 0) {
        __android_log_print(ANDROID_LOG_WARN, kTag, "encoding %d is not supported", audioFormat);
        return SETUP_INVALIDFORMAT;
    }
    int channels = channelMasks ? env->GetIntField(channelMasks, gMasksCount) : 0;
    if (channels < 1 || channels > 8) return SETUP_INVALIDCHANNELMASK;
    if (jRate == nullptr || env->GetArrayLength(jRate) < 1 || jSession == nullptr ||
        env->GetArrayLength(jSession) < 1) {
        return SETUP_NATIVEINITFAILED;
    }
    jint rate = 0;
    env->GetIntArrayRegion(jRate, 0, 1, &rate);
    jint flags = attributes ? env->GetIntField(attributes, gAttrFlags) : 0;
    int frameBytes = channels * bytesPerSample(enc);
    uint32_t capacity = bufferBytes > 0 ? uint32_t(bufferBytes / frameBytes) : 0;

    auto held = std::make_shared<Track>();
    Track* t = held.get();
    t->frameBytes = frameBytes;
    t->encoding = enc;
    t->isStatic = mode == MODE_STATIC;
    t->lowLatency = (flags & FLAG_LOW_LATENCY) != 0;
    andruna_audio_config c{};
    c.size = sizeof(c);
    c.direction = ANDRUNA_AUDIO_OUTPUT;
    c.sample_rate = uint32_t(rate);
    c.channels = uint32_t(channels);
    c.encoding = enc;
    c.capacity_frames = capacity;
    c.flags = t->lowLatency ? ANDRUNA_AUDIO_LOW_LATENCY : 0;
    t->info.size = sizeof(t->info);
    int32_t r = andruna_audio_open(&c, &t->info, &t->h);
    if (r != 0) {
        __android_log_print(ANDROID_LOG_WARN, kTag, "cannot open the audio output (error %d)", r);
        return SETUP_NATIVEINITFAILED;
    }
    if (t->isStatic) {
        t->staticData.resize(size_t(bufferBytes > 0 ? bufferBytes : 0));
    }
    t->weakRef = env->NewGlobalRef(weakThis);
    jint actual = jint(t->info.sample_rate);
    env->SetIntArrayRegion(jRate, 0, 1, &actual);
    jint session = 0;
    env->GetIntArrayRegion(jSession, 0, 1, &session);
    if (session <= 0) {
        session = newSessionId();
        env->SetIntArrayRegion(jSession, 0, 1, &session);
    }
    andruna::setHeld(env, thiz, gTrackField, std::move(held));
    return SUCCESS;
}

void atRelease(JNIEnv* env, jobject thiz) {
    const auto t = andruna::takeHeld<Track>(env, thiz, gTrackField);
    if (!t) return;
    std::lock_guard<std::mutex> control(t->control);
    {
        std::lock_guard<std::mutex> l(t->mu);
        t->released = true;
    }
    stopFeeder(t);
    if (t->monitorJoinable) {
        t->monitorRun = false;
        pthread_join(t->monitor, nullptr);
    }
    setCounted(t, false);
    andruna_audio_close(t->h);
    // Only the monitor used it.
    if (t->weakRef) env->DeleteGlobalRef(t->weakRef);
    t->weakRef = nullptr;
}

andruna::Held<Track> need(JNIEnv* env, jobject thiz) {
    auto t = trackOf(env, thiz);
    if (!t) {
        jniThrowException(env, "java/lang/IllegalStateException",
                          "Unable to retrieve AudioTrack pointer");
    }
    return t;
}

void atStart(JNIEnv* env, jobject thiz) {
    const auto t = need(env, thiz);
    if (!t) return;
    std::lock_guard<std::mutex> control(t->control);
    if (t->released) return;
    struct andruna_audio_status s = statusOf(t);
    if (t->isStatic) {
        if (s.state != ANDRUNA_AUDIO_STATE_PAUSED) {
            stopFeeder(t);
            andruna_audio_stop_now(t->h);
            andruna_audio_flush(t->h);
            s = statusOf(t);
            t->posBase = s.position - t->staticStart;
            t->feeding = true;
            if (pthread_create(&t->feeder, nullptr, feederMain, t) == 0) {
                t->feederJoinable = true;
            } else {
                t->feeding = false;
            }
        }
    } else if (s.state == ANDRUNA_AUDIO_STATE_OPEN || s.state == ANDRUNA_AUDIO_STATE_STOPPED) {
        t->posBase = s.position;
    }
    andruna_audio_start(t->h);
    setCounted(t, true);
}

void atStop(JNIEnv* env, jobject thiz) {
    const auto t = need(env, thiz);
    if (!t) return;
    std::lock_guard<std::mutex> control(t->control);
    if (t->isStatic) {
        // A static track stops at once (and plays from its start next).
        stopFeeder(t);
        andruna_audio_stop_now(t->h);
        t->staticStart = 0;
    } else {
        andruna_audio_stop(t->h);
    }
    setCounted(t, false);
}

void atPause(JNIEnv* env, jobject thiz) {
    const auto t = need(env, thiz);
    if (!t) return;
    std::lock_guard<std::mutex> control(t->control);
    andruna_audio_pause(t->h);
    setCounted(t, false);
}

void atFlush(JNIEnv* env, jobject thiz) {
    const auto t = need(env, thiz);
    if (!t || t->isStatic) return;
    if (andruna_audio_flush(t->h) == 0) {
        t->posBase = statusOf(t).position;
    }
}

// Copies `bytes` bytes at `src` (already in the track's format) into the
// stream, in chunks; returns the bytes queued or an error.
jint writeBytes(Track* t, const uint8_t* src, size_t bytes, bool blocking) {
    size_t frames = bytes / size_t(t->frameBytes);
    int64_t n = andruna_audio_write(t->h, src, uint32_t(frames), blocking ? -1 : 0);
    if (n < 0) return n == -ENODEV ? ERROR_DEAD_OBJECT : ERROR;
    return jint(n * t->frameBytes);
}

jint staticWrite(Track* t, const uint8_t* src, size_t bytes) {
    std::lock_guard<std::mutex> l(t->mu);
    size_t n = std::min(bytes, t->staticData.size());
    memcpy(t->staticData.data(), src, n);
    t->staticFrames = uint32_t(n / size_t(t->frameBytes));
    return jint(n);
}

template <typename Get>
jint writeArray(JNIEnv* env, Track* t, size_t elemSize, jint offset, jint count, bool blocking,
                Get get) {
    if (offset < 0 || count < 0) return ERROR_BAD_VALUE;
    size_t bytes = size_t(count) * elemSize;
    if (t->isStatic) {
        std::vector<uint8_t> buf(bytes);
        get(buf.data(), offset, count);
        if (env->ExceptionCheck()) return ERROR_BAD_VALUE;
        return jint(staticWrite(t, buf.data(), bytes) / jint(elemSize));
    }
    // Chunks of whole frames, so that a blocking write does not hold a
    // large copy and a non-blocking one stops at the first partial chunk.
    size_t chunkFrames = std::max<size_t>(1, 16384 / size_t(t->frameBytes));
    size_t frameElems = size_t(t->frameBytes) / elemSize;
    std::vector<uint8_t> buf(chunkFrames * size_t(t->frameBytes));
    size_t done = 0;  // elements
    size_t total = size_t(count) / frameElems * frameElems;
    while (done < total) {
        size_t elems = std::min(total - done, chunkFrames * frameElems);
        get(buf.data(), offset + jint(done), jint(elems));
        if (env->ExceptionCheck()) return ERROR_BAD_VALUE;
        jint w = writeBytes(t, buf.data(), elems * elemSize, blocking);
        if (w < 0) return done > 0 ? jint(done) : w;
        done += size_t(w) / elemSize;
        if (size_t(w) < elems * elemSize) break;
    }
    return jint(done);
}

jint atWriteBytes(JNIEnv* env, jobject thiz, jbyteArray data, jint offset, jint size, jint,
                  jboolean blocking) {
    const auto t = need(env, thiz);
    if (!t) return ERROR;
    if (!data) return ERROR_BAD_VALUE;
    return writeArray(env, t, 1, offset, size, blocking, [&](uint8_t* dst, jint off, jint n) {
        env->GetByteArrayRegion(data, off, n, reinterpret_cast<jbyte*>(dst));
    });
}

jint atWriteShorts(JNIEnv* env, jobject thiz, jshortArray data, jint offset, jint size, jint,
                   jboolean blocking) {
    const auto t = need(env, thiz);
    if (!t) return ERROR;
    if (!data) return ERROR_BAD_VALUE;
    return writeArray(env, t, 2, offset, size, blocking, [&](uint8_t* dst, jint off, jint n) {
        env->GetShortArrayRegion(data, off, n, reinterpret_cast<jshort*>(dst));
    });
}

jint atWriteFloats(JNIEnv* env, jobject thiz, jfloatArray data, jint offset, jint size, jint,
                   jboolean blocking) {
    const auto t = need(env, thiz);
    if (!t) return ERROR;
    if (!data) return ERROR_BAD_VALUE;
    return writeArray(env, t, 4, offset, size, blocking, [&](uint8_t* dst, jint off, jint n) {
        env->GetFloatArrayRegion(data, off, n, reinterpret_cast<jfloat*>(dst));
    });
}

jint atWriteBuffer(JNIEnv* env, jobject thiz, jobject buffer, jint position, jint size, jint,
                   jboolean blocking) {
    const auto t = need(env, thiz);
    if (!t) return ERROR;
    auto* p = static_cast<uint8_t*>(env->GetDirectBufferAddress(buffer));
    if (!p || position < 0 || size < 0) return ERROR_BAD_VALUE;
    if (t->isStatic) return staticWrite(t, p + position, size_t(size));
    size_t bytes = size_t(size) / size_t(t->frameBytes) * size_t(t->frameBytes);
    return writeBytes(t, p + position, bytes, blocking);
}

jint atReloadStatic(JNIEnv* env, jobject thiz) {
    const auto t = need(env, thiz);
    if (!t) return ERROR;
    if (!t->isStatic) return ERROR_INVALID_OPERATION;
    std::lock_guard<std::mutex> control(t->control);
    stopFeeder(t);
    andruna_audio_stop_now(t->h);
    t->staticStart = 0;
    t->posBase = statusOf(t).position;
    return SUCCESS;
}

jint atGetBufferSize(JNIEnv* env, jobject thiz) {
    const auto t = need(env, thiz);
    if (!t) return ERROR;
    return jint(statusOf(t).buffer_frames);
}

jint atSetBufferSize(JNIEnv* env, jobject thiz, jint frames) {
    const auto t = need(env, thiz);
    if (!t) return ERROR;
    if (t->isStatic) return ERROR_INVALID_OPERATION;
    if (frames < 0) return ERROR_BAD_VALUE;
    return andruna_audio_set_buffer(t->h, uint32_t(frames));
}

jint atGetCapacity(JNIEnv* env, jobject thiz) {
    const auto t = need(env, thiz);
    return t ? jint(t->info.capacity_frames) : ERROR;
}

void atSetVolume(JNIEnv* env, jobject thiz, jfloat l, jfloat r) {
    const auto t = need(env, thiz);
    if (t) andruna_audio_set_volume(t->h, l, r);
}

jint atSetPlaybackRate(JNIEnv* env, jobject thiz, jint rate) {
    const auto t = need(env, thiz);
    if (!t) return ERROR;
    // Only the track's own rate: the stream's rate is fixed when it opens.
    return uint32_t(rate) == t->info.sample_rate ? SUCCESS : ERROR_INVALID_OPERATION;
}

jint atGetPlaybackRate(JNIEnv* env, jobject thiz) {
    const auto t = need(env, thiz);
    return t ? jint(t->info.sample_rate) : ERROR;
}

void atSetPlaybackParams(JNIEnv* env, jobject thiz, jobject params) {
    const auto t = need(env, thiz);
    if (!t || !params) return;
    jclass c = env->GetObjectClass(params);
    jmethodID speed = env->GetMethodID(c, "getSpeed", "()F");
    jmethodID pitch = env->GetMethodID(c, "getPitch", "()F");
    if (!speed || !pitch) {
        env->ExceptionClear();
        return;
    }
    float s = env->CallFloatMethod(params, speed);
    float p = env->CallFloatMethod(params, pitch);
    if (env->ExceptionCheck()) {
        // A value that was not set: the track's own.
        env->ExceptionClear();
        return;
    }
    if (fabsf(s - 1.0f) > 1e-6f || fabsf(p - 1.0f) > 1e-6f) {
        jniThrowException(env, "java/lang/IllegalArgumentException",
                          "only normal speed and pitch are supported");
    }
}

jobject atGetPlaybackParams(JNIEnv* env, jobject thiz) {
    const auto t = need(env, thiz);
    if (!t) return nullptr;
    jclass c = env->FindClass("android/media/PlaybackParams");
    if (!c) return nullptr;
    jmethodID ctor = env->GetMethodID(c, "<init>", "()V");
    jmethodID setSpeed = env->GetMethodID(c, "setSpeed", "(F)Landroid/media/PlaybackParams;");
    jmethodID setPitch = env->GetMethodID(c, "setPitch", "(F)Landroid/media/PlaybackParams;");
    if (!ctor || !setSpeed || !setPitch) return nullptr;
    jobject p = env->NewObject(c, ctor);
    if (!p) return nullptr;
    jobject r = env->CallObjectMethod(p, setSpeed, 1.0f);
    if (r) env->DeleteLocalRef(r);
    r = env->CallObjectMethod(p, setPitch, 1.0f);
    if (r) env->DeleteLocalRef(r);
    return p;
}

jint atSetMarker(JNIEnv* env, jobject thiz, jint m) {
    const auto t = need(env, thiz);
    if (!t) return ERROR;
    t->marker = m;
    if (m > 0) ensureMonitor(t);
    return SUCCESS;
}

jint atGetMarker(JNIEnv* env, jobject thiz) {
    const auto t = need(env, thiz);
    return t ? t->marker.load() : ERROR;
}

jint atSetPeriod(JNIEnv* env, jobject thiz, jint p) {
    const auto t = need(env, thiz);
    if (!t) return ERROR;
    t->period = p;
    if (p > 0) ensureMonitor(t);
    return SUCCESS;
}

jint atGetPeriod(JNIEnv* env, jobject thiz) {
    const auto t = need(env, thiz);
    return t ? t->period.load() : ERROR;
}

jlong atWrittenFrames(JNIEnv* env, jobject thiz) {
    const auto t = need(env, thiz);
    if (!t) return 0;
    return t->isStatic ? jlong(t->staticFrames) : jlong(statusOf(t).written);
}

jint atSetPosition(JNIEnv* env, jobject thiz, jint pos) {
    const auto t = need(env, thiz);
    if (!t) return ERROR;
    struct andruna_audio_status s = statusOf(t);
    if (!t->isStatic || s.state == ANDRUNA_AUDIO_STATE_STARTED) return ERROR_INVALID_OPERATION;
    if (pos < 0 || uint32_t(pos) > t->staticFrames) return ERROR_BAD_VALUE;
    t->staticStart = uint32_t(pos);
    return SUCCESS;
}

jint atGetPosition(JNIEnv* env, jobject thiz) {
    const auto t = need(env, thiz);
    if (!t) return ERROR;
    uint64_t p = statusOf(t).position - t->posBase;
    if (t->isStatic && t->loopCount != 0 && t->loopEnd > t->loopStart && p >= t->loopEnd) {
        // In a loop the position stays within it, as Android's does.
        uint64_t len = t->loopEnd - t->loopStart;
        p = t->loopStart + (p - t->loopStart) % len;
    }
    return jint(uint32_t(p));
}

jint atGetLatency(JNIEnv* env, jobject thiz) {
    const auto t = need(env, thiz);
    if (!t) return ERROR;
    // The queue's capacity plus the endpoint's buffer (two periods), in ms.
    uint32_t frames = t->info.capacity_frames + 2 * t->info.burst_frames + t->info.latency_frames;
    return jint(uint64_t(frames) * 1000 / std::max<uint32_t>(1, t->info.sample_rate));
}

jint atUnderruns(JNIEnv* env, jobject thiz) {
    const auto t = need(env, thiz);
    return t ? jint(statusOf(t).underruns) : ERROR;
}

jint atFlags(JNIEnv* env, jobject thiz) {
    const auto t = need(env, thiz);
    if (!t) return ERROR;
    return (t->info.flags & ANDRUNA_AUDIO_LOW_LATENCY) || t->lowLatency ? OUTPUT_FLAG_FAST : 0;
}

jint atTimestamp(JNIEnv* env, jobject thiz, jlongArray out) {
    const auto t = need(env, thiz);
    if (!t) return ERROR;
    if (!out || env->GetArrayLength(out) < 2) return ERROR_BAD_VALUE;
    struct andruna_audio_status s = statusOf(t);
    if (s.position_ns == 0 || s.position < t->posBase) return ERROR_WOULD_BLOCK;
    jlong v[2] = {jlong(s.position - t->posBase), jlong(s.position_ns)};
    env->SetLongArrayRegion(out, 0, 2, v);
    return SUCCESS;
}

jobject atMetrics(JNIEnv* env, jobject thiz) {
    if (!need(env, thiz)) return nullptr;
    jclass c = env->FindClass("android/os/PersistableBundle");
    if (!c) return nullptr;
    jmethodID ctor = env->GetMethodID(c, "<init>", "()V");
    return ctor ? env->NewObject(c, ctor) : nullptr;
}

jint atSetLoop(JNIEnv* env, jobject thiz, jint start, jint end, jint count) {
    const auto t = need(env, thiz);
    if (!t) return ERROR;
    if (!t->isStatic) return ERROR_INVALID_OPERATION;
    if (count != 0 && (start < 0 || end <= start || uint32_t(end) > t->staticFrames)) {
        return ERROR_BAD_VALUE;
    }
    t->loopStart = uint32_t(start);
    t->loopEnd = uint32_t(end);
    t->loopCount = count;
    return SUCCESS;
}

jint atOutputSampleRate(JNIEnv*, jclass, jint) {
    Output o = defaultOutput();
    return o.rate ? jint(o.rate) : 44100;
}

jint atMinBufferSize(JNIEnv*, jclass, jint rate, jint channels, jint format) {
    uint32_t enc = hostEncoding(format);
    if (enc == 0 || channels < 1 || channels > 8 || rate <= 0) return ERROR;
    // No output to query: AudioTrack.ERROR, as Android answers.
    if (defaultOutput().rate == 0) return ERROR;
    // Two engine periods (10 ms each) at the track's rate.
    int frames = std::max(rate / 50, 256);
    return frames * channels * bytesPerSample(enc);
}

jint atAuxEffect(JNIEnv* env, jobject thiz, jint effectId) {
    if (!need(env, thiz)) return ERROR;
    return effectId == 0 ? SUCCESS : ERROR_BAD_VALUE;  // no effects exist
}

jint atAuxLevel(JNIEnv* env, jobject thiz, jfloat) {
    return need(env, thiz) ? SUCCESS : ERROR;
}

jboolean atSetOutputDevice(JNIEnv* env, jobject thiz, jint id) {
    const auto t = trackOf(env, thiz);
    if (!t) return JNI_FALSE;
    // Only the default output: streams follow it.
    return id == 0 || uint32_t(id) == defaultOutput().id ? JNI_TRUE : JNI_FALSE;
}

jintArray atRoutedDevices(JNIEnv* env, jobject thiz) {
    const auto t = need(env, thiz);
    if (!t) return nullptr;
    uint32_t id = statusOf(t).device_id;
    jintArray a = env->NewIntArray(id ? 1 : 0);
    if (a && id) {
        jint v = jint(id);
        env->SetIntArrayRegion(a, 0, 1, &v);
    }
    return a;
}

void atEnableDeviceCallback(JNIEnv* env, jobject thiz) {
    const auto t = need(env, thiz);
    if (!t) return;
    t->deviceCallback = true;
    ensureMonitor(t);
}

void atDisableDeviceCallback(JNIEnv* env, jobject thiz) {
    const auto t = trackOf(env, thiz);
    if (t) t->deviceCallback = false;
}

jint atVolumeShaper(JNIEnv* env, jobject thiz, jobject, jobject) {
    return need(env, thiz) ? ERROR_INVALID_OPERATION : ERROR;
}

jobject atVolumeShaperState(JNIEnv*, jobject, jint) {
    return nullptr;
}

jint atInvalidOperation_ii(JNIEnv* env, jobject thiz, jint, jint) {
    return need(env, thiz) ? ERROR_INVALID_OPERATION : ERROR;
}

jint atInvalidOperation_i(JNIEnv* env, jobject thiz, jint) {
    return need(env, thiz) ? ERROR_INVALID_OPERATION : ERROR;
}

jint atInvalidOperation_f(JNIEnv* env, jobject thiz, jfloat) {
    return need(env, thiz) ? ERROR_INVALID_OPERATION : ERROR;
}

jint atInvalidOperation_F(JNIEnv* env, jobject thiz, jfloatArray) {
    return need(env, thiz) ? ERROR_INVALID_OPERATION : ERROR;
}

jint atInvalidOperation_I(JNIEnv* env, jobject thiz, jintArray) {
    return need(env, thiz) ? ERROR_INVALID_OPERATION : ERROR;
}

jint atPortId(JNIEnv* env, jobject thiz) {
    const auto t = need(env, thiz);
    return t ? jint(statusOf(t).device_id) : ERROR;
}

void atVoid_ii(JNIEnv*, jobject, jint, jint) {}
void atVoid_s(JNIEnv*, jobject, jstring) {}
void atVoid_i(JNIEnv*, jobject, jint) {}

jint atSetStartThreshold(JNIEnv* env, jobject thiz, jint frames) {
    const auto t = need(env, thiz);
    if (!t) return ERROR;
    if (frames < 1) return ERROR_BAD_VALUE;
    // Playback starts at once; the threshold is kept for the getter.
    t->startThreshold = std::min<jint>(frames, jint(t->info.capacity_frames));
    return t->startThreshold;
}

jint atGetStartThreshold(JNIEnv* env, jobject thiz) {
    const auto t = need(env, thiz);
    if (!t) return ERROR;
    return t->startThreshold > 0 ? t->startThreshold : jint(t->info.burst_frames);
}

jlong atFlushFromFrame(JNIEnv* env, jobject thiz, jint, jlong) {
    return need(env, thiz) ? ERROR_INVALID_OPERATION : ERROR;
}

jint atFlushFromFrameSupport(JNIEnv*, jclass, jint, jint, jobject, jobject) {
    return 0;  // unsupported
}

// ---- android.media.AudioSystem

// AudioSystem.getParameters. The audio service's volume watch asks for
// "andruna.volume_wait=<generation>": the call returns when Windows
// reports a change of the output's volume or mute (or after a minute) with
// "andruna.volume_generation=<new>". There is no audio HAL to ask for
// other keys: they answer "", as before.
jstring asGetParameters(JNIEnv* env, jclass, jstring keys) {
    static const char kWait[] = "andruna.volume_wait=";
    if (keys && andruna_audio_volume_wait) {
        const char* k = env->GetStringUTFChars(keys, nullptr);
        bool wait = k && strncmp(k, kWait, sizeof(kWait) - 1) == 0;
        unsigned long long seen = wait ? strtoull(k + sizeof(kWait) - 1, nullptr, 10) : 0;
        if (k) env->ReleaseStringUTFChars(keys, k);
        if (wait) {
            uint32_t g = andruna_audio_volume_wait(uint32_t(seen), 60ll * 1000000000);
            char out[64];
            snprintf(out, sizeof out, "andruna.volume_generation=%u", g);
            return env->NewStringUTF(out);
        }
    }
    return env->NewStringUTF("");
}

jint asPrimaryRate(JNIEnv*, jclass) {
    return jint(defaultOutput().rate);
}

jint asPrimaryFrameCount(JNIEnv*, jclass) {
    // The engine's default period, 10 ms.
    return jint(defaultOutput().rate / 100);
}

jint asOutputLatency(JNIEnv*, jclass, jint) {
    // Two engine periods.
    return defaultOutput().rate ? 20 : -1;
}

jint asNewSessionId(JNIEnv*, jclass) {
    return newSessionId();
}

jboolean asStreamActive(JNIEnv*, jclass, jint, jint) {
    // What this process plays (other processes' streams are not visible).
    return gPlaying.load() > 0 ? JNI_TRUE : JNI_FALSE;
}

jfloat asMasterVolume(JNIEnv*, jclass) {
    int32_t v = 0, m = 0;
    if (andruna_audio_volume(0, -1, -1, &v, &m) != 0) return -1.0f;
    return float(v) / 1000.0f;
}

jboolean asMasterMute(JNIEnv*, jclass) {
    int32_t v = 0, m = 0;
    if (andruna_audio_volume(0, -1, -1, &v, &m) != 0) return JNI_FALSE;
    return m ? JNI_TRUE : JNI_FALSE;
}

jint asSetMasterVolume(JNIEnv*, jclass, jfloat v) {
    if (!(v >= 0.0f && v <= 1.0f)) return ERROR_BAD_VALUE;
    return andruna_audio_volume(0, int32_t(lrintf(v * 1000.0f)), -1, nullptr, nullptr) == 0 ? SUCCESS
                                                                                          : 1;
}

jint asSetMasterMute(JNIEnv*, jclass, jboolean mute) {
    return andruna_audio_volume(0, -1, mute ? 1 : 0, nullptr, nullptr) == 0 ? SUCCESS : 1;
}

// audio_devices_t of an endpoint kind.
jint internalType(const andruna_audio_device& d) {
    if (d.input) {
        constexpr jint IN = jint(0x80000000u);
        switch (d.kind) {
            case ANDRUNA_AUDIO_KIND_HEADSET:
                return IN | 0x10;  // WIRED_HEADSET
            case ANDRUNA_AUDIO_KIND_USB_DEVICE:
                return IN | 0x1000;
            case ANDRUNA_AUDIO_KIND_USB_HEADSET:
                return IN | 0x2000000;
            case ANDRUNA_AUDIO_KIND_BLUETOOTH_SCO:
            case ANDRUNA_AUDIO_KIND_BLUETOOTH_A2DP:
                return IN | 0x8;  // BLUETOOTH_SCO_HEADSET
            case ANDRUNA_AUDIO_KIND_LINE:
                return IN | 0x8000;
            case ANDRUNA_AUDIO_KIND_HDMI:
                return IN | 0x20;
            case ANDRUNA_AUDIO_KIND_SPDIF:
                return IN | 0x10000;
            default:
                return IN | 0x4;  // BUILTIN_MIC
        }
    }
    switch (d.kind) {
        case ANDRUNA_AUDIO_KIND_SPEAKER:
            return 0x2;
        case ANDRUNA_AUDIO_KIND_HEADSET:
            return 0x4;
        case ANDRUNA_AUDIO_KIND_HEADPHONES:
            return 0x8;
        case ANDRUNA_AUDIO_KIND_BLUETOOTH_A2DP:
            return 0x80;
        case ANDRUNA_AUDIO_KIND_BLUETOOTH_SCO:
            return 0x20;  // BLUETOOTH_SCO_HEADSET
        case ANDRUNA_AUDIO_KIND_HDMI:
            return 0x400;
        case ANDRUNA_AUDIO_KIND_USB_DEVICE:
            return 0x4000;
        case ANDRUNA_AUDIO_KIND_USB_HEADSET:
            return 0x4000000;
        case ANDRUNA_AUDIO_KIND_SPDIF:
            return 0x80000;
        case ANDRUNA_AUDIO_KIND_HANDSET:
            return 0x1;  // EARPIECE
        default:
            return 0x20000;  // LINE
    }
}

jintArray intArray(JNIEnv* env, std::initializer_list<jint> v) {
    jintArray a = env->NewIntArray(jint(v.size()));
    if (a) env->SetIntArrayRegion(a, 0, jint(v.size()), v.begin());
    return a;
}

jint asListPorts(JNIEnv* env, jclass, jobject list, jintArray generation) {
    if (generation != nullptr && env->GetArrayLength(generation) > 0) {
        jint g = jint(andruna_audio_generation());
        env->SetIntArrayRegion(generation, 0, 1, &g);
    }
    andruna_audio_device d[32];
    int n = std::min(andruna_audio_devices(d, 32), 32);
    jclass handleCls = env->FindClass("android/media/AudioHandle");
    jclass portCls = env->FindClass("android/media/AudioDevicePort");
    jclass gainCls = env->FindClass("android/media/AudioGain");
    jclass listCls = env->FindClass("java/util/ArrayList");
    if (!handleCls || !portCls || !gainCls || !listCls) {
        env->ExceptionClear();
        return ERROR;
    }
    jmethodID handleCtor = env->GetMethodID(handleCls, "<init>", "(I)V");
    jmethodID portCtor = env->GetMethodID(
            portCls, "<init>",
            "(Landroid/media/AudioHandle;Ljava/lang/String;[I[I[I[I[Landroid/media/AudioGain;"
            "ILjava/lang/String;[I[I)V");
    jmethodID add = env->GetMethodID(listCls, "add", "(Ljava/lang/Object;)Z");
    if (!handleCtor || !portCtor || !add) {
        env->ExceptionClear();
        return ERROR;
    }
    for (int i = 0; i < n; i++) {
        const andruna_audio_device& e = d[i];
        jobject h = env->NewObject(handleCls, handleCtor, jint(e.id));
        jstring name = env->NewStringUTF(e.name);
        jstring address = env->NewStringUTF("");
        // CHANNEL_OUT_MONO/STEREO, CHANNEL_IN_MONO/STEREO.
        jintArray rates = intArray(env, {jint(e.sample_rate)});
        jintArray masks = e.input ? intArray(env, {0x10, 0xc}) : intArray(env, {0x4, 0xc});
        jintArray indexMasks = env->NewIntArray(0);
        jintArray formats = intArray(env, {ENCODING_PCM_16BIT, ENCODING_PCM_FLOAT});
        jobjectArray gains = env->NewObjectArray(0, gainCls, nullptr);
        jintArray none1 = env->NewIntArray(0);
        jintArray none2 = env->NewIntArray(0);
        jobject port = env->NewObject(portCls, portCtor, h, name, rates, masks, indexMasks, formats,
                                      gains, internalType(e), address, none1, none2);
        if (port) {
            env->CallBooleanMethod(list, add, port);
            env->DeleteLocalRef(port);
        }
        if (env->ExceptionCheck()) {
            env->ExceptionDescribe();
            env->ExceptionClear();
        }
        for (jobject o : {(jobject)h, (jobject)name, (jobject)address, (jobject)rates,
                          (jobject)masks, (jobject)indexMasks, (jobject)formats, (jobject)gains,
                          (jobject)none1, (jobject)none2}) {
            if (o) env->DeleteLocalRef(o);
        }
    }
    return SUCCESS;
}

jint asListPatches(JNIEnv* env, jclass, jobject, jintArray generation) {
    // No patches: Windows routes each stream to its endpoint.
    if (generation != nullptr && env->GetArrayLength(generation) > 0) {
        jint g = jint(andruna_audio_generation());
        env->SetIntArrayRegion(generation, 0, 1, &g);
    }
    return SUCCESS;
}

jint asDeviceConnectionState(JNIEnv*, jclass, jint device, jstring) {
    andruna_audio_device d[32];
    int n = std::min(andruna_audio_devices(d, 32), 32);
    for (int i = 0; i < n; i++) {
        if (internalType(d[i]) == device) return 1;  // AVAILABLE
    }
    return 0;
}

// ---- android.media.AudioPortEventHandler: port list updates.

struct PortEvents {
    jobject weakRef = nullptr;
    std::atomic<bool> run{true};
    pthread_t thread{};
};

std::mutex gPortMu;
std::vector<PortEvents*> gPortEvents;
jclass gPortHandlerClass;
jmethodID gPortPost;

void* portEventsMain(void* p) {
    auto* e = static_cast<PortEvents*>(p);
    Attached a("AudioPortEvents");
    if (!a.env) return nullptr;
    uint32_t g = andruna_audio_generation();
    while (e->run.load()) {
        for (int i = 0; i < 10 && e->run.load(); i++) usleep(100000);
        uint32_t now = andruna_audio_generation();
        if (now != g) {
            g = now;
            // AUDIOPORT_EVENT_PORT_LIST_UPDATED
            a.env->CallStaticVoidMethod(gPortHandlerClass, gPortPost, e->weakRef, 1, 0, 0, nullptr);
            if (a.env->ExceptionCheck()) a.env->ExceptionClear();
        }
    }
    return nullptr;
}

void portEventsSetup(JNIEnv* env, jobject thiz, jobject weakThis) {
    auto* e = new PortEvents();
    e->weakRef = env->NewGlobalRef(weakThis);
    if (pthread_create(&e->thread, nullptr, portEventsMain, e) != 0) {
        env->DeleteGlobalRef(e->weakRef);
        delete e;
        return;
    }
    std::lock_guard<std::mutex> l(gPortMu);
    gPortEvents.push_back(e);
    (void)thiz;
}

void portEventsFinalize(JNIEnv* env, jobject) {
    // One handler per process (AudioManager's); end them all.
    std::vector<PortEvents*> all;
    {
        std::lock_guard<std::mutex> l(gPortMu);
        all.swap(gPortEvents);
    }
    for (PortEvents* e : all) {
        e->run = false;
        pthread_join(e->thread, nullptr);
        env->DeleteGlobalRef(e->weakRef);
        delete e;
    }
}

// ---- android.media.ToneGenerator

struct ToneSeg {
    uint16_t f1, f2;     // Hz (0: silence)
    uint16_t ms;         // 0: until stopped
};

struct ToneDef {
    int type;
    ToneSeg segs[4];
    int8_t repeat;       // -1: forever; n: segments repeated n more times
};

// Tone types (ToneGenerator.TONE_*): DTMF digits, then common supervisory
// and proprietary tones (CEPT values where Android uses them).
const ToneDef kTones[] = {
        {0, {{941, 1336, 0}}, 0},   {1, {{697, 1209, 0}}, 0},   {2, {{697, 1336, 0}}, 0},
        {3, {{697, 1477, 0}}, 0},   {4, {{770, 1209, 0}}, 0},   {5, {{770, 1336, 0}}, 0},
        {6, {{770, 1477, 0}}, 0},   {7, {{852, 1209, 0}}, 0},   {8, {{852, 1336, 0}}, 0},
        {9, {{852, 1477, 0}}, 0},   {10, {{941, 1209, 0}}, 0},  {11, {{941, 1477, 0}}, 0},
        {12, {{697, 1633, 0}}, 0},  {13, {{770, 1633, 0}}, 0},  {14, {{852, 1633, 0}}, 0},
        {15, {{941, 1633, 0}}, 0},
        {16, {{425, 0, 0}}, 0},                          // SUP_DIAL
        {17, {{425, 0, 500}, {0, 0, 500}}, -1},          // SUP_BUSY
        {18, {{425, 0, 200}, {0, 0, 200}}, -1},          // SUP_CONGESTION
        {19, {{425, 0, 200}}, 0},                        // SUP_RADIO_ACK
        {20, {{425, 0, 200}, {0, 0, 200}}, 2},           // SUP_RADIO_NOTAVAIL
        {21, {{950, 0, 330}, {1400, 0, 330}, {1800, 0, 330}, {0, 0, 1000}}, -1},  // SUP_ERROR
        {22, {{425, 0, 200}, {0, 0, 600}, {425, 0, 200}, {0, 0, 3000}}, -1},     // SUP_CALL_WAITING
        {23, {{425, 0, 1000}, {0, 0, 4000}}, -1},        // SUP_RINGTONE
        {24, {{400, 1200, 35}}, 0},                      // PROP_BEEP
        {25, {{1200, 0, 100}, {0, 0, 100}}, 2},          // PROP_ACK
        {26, {{300, 400, 400}, {0, 0, 1000}}, -1},       // PROP_NACK
        {27, {{400, 1200, 200}}, 0},                     // PROP_PROMPT
        {28, {{400, 1200, 35}, {0, 0, 200}, {400, 1200, 35}}, 0},  // PROP_BEEP2
};

struct Tone {
    std::mutex control;  // held while a tone starts or ends
    bool released = false;
    uint64_t h = 0;
    uint32_t rate = 0;
    float volume = 1.0f;
    std::atomic<bool> run{false};
    pthread_t thread{};
    bool joinable = false;
    const ToneDef* def = nullptr;
    int durationMs = -1;
    int session = 0;
};

jfieldID gToneField;  // ToneGenerator.mNativeContext

andruna::Held<Tone> toneOf(JNIEnv* env, jobject thiz) {
    return andruna::heldOf<Tone>(env, thiz, gToneField);
}

void* toneMain(void* p) {
    Tone* t = static_cast<Tone*>(p);
    const uint32_t chunk = t->rate / 100;
    std::vector<int16_t> buf(chunk);
    double ph1 = 0, ph2 = 0;
    int64_t endNs = t->durationMs >= 0 ? nowNs() + int64_t(t->durationMs) * 1000000 : INT64_MAX;
    int segCount = 0;
    while (segCount < 4 && (t->def->segs[segCount].f1 || t->def->segs[segCount].ms)) segCount++;
    int repeats = t->def->repeat;
    andruna_audio_start(t->h);
    bool done = false;
    while (t->run.load() && !done) {
        for (int s = 0; s < segCount && t->run.load() && !done; s++) {
            const ToneSeg& g = t->def->segs[s];
            uint64_t left = g.ms ? uint64_t(g.ms) * t->rate / 1000 : UINT64_MAX;
            while (left > 0 && t->run.load()) {
                if (nowNs() >= endNs) {
                    done = true;
                    break;
                }
                uint32_t n = uint32_t(std::min<uint64_t>(left, chunk));
                for (uint32_t i = 0; i < n; i++) {
                    double v = 0;
                    if (g.f1) v += sin(ph1);
                    if (g.f2) v += sin(ph2);
                    v *= (g.f2 ? 0.5 : 1.0) * 0.5 * t->volume;
                    buf[i] = int16_t(lrint(v * 32767.0));
                    ph1 += 2 * M_PI * g.f1 / t->rate;
                    ph2 += 2 * M_PI * g.f2 / t->rate;
                }
                if (andruna_audio_write(t->h, buf.data(), n, 200000000) < 0) {
                    done = true;
                    break;
                }
                left -= n;
            }
        }
        if (repeats == 0) break;
        if (repeats > 0) repeats--;
    }
    if (t->run.load()) {
        andruna_audio_stop(t->h);  // the queued part plays out
    } else {
        andruna_audio_stop_now(t->h);
    }
    return nullptr;
}

void toneStopThread(Tone* t) {
    t->run = false;
    if (t->joinable) {
        pthread_join(t->thread, nullptr);
        t->joinable = false;
    }
}

void toneSetup(JNIEnv* env, jobject thiz, jint, jint volume, jstring) {
    auto t = std::make_shared<Tone>();
    andruna_audio_config c{};
    c.size = sizeof(c);
    c.direction = ANDRUNA_AUDIO_OUTPUT;
    c.channels = 1;
    c.encoding = ANDRUNA_AUDIO_PCM_16;
    andruna_audio_info info{};
    info.size = sizeof(info);
    if (andruna_audio_open(&c, &info, &t->h) != 0) {
        jniThrowException(env, "java/lang/RuntimeException", "Init failed");
        return;
    }
    t->rate = info.sample_rate;
    t->volume = std::clamp(float(volume) / 100.0f, 0.0f, 1.0f);
    t->session = newSessionId();
    andruna::setHeld(env, thiz, gToneField, std::move(t));
}

void toneRelease(JNIEnv* env, jobject thiz) {
    const auto t = andruna::takeHeld<Tone>(env, thiz, gToneField);
    if (!t) return;
    std::lock_guard<std::mutex> control(t->control);
    t->released = true;
    toneStopThread(t);
    andruna_audio_close(t->h);
}

jboolean toneStart(JNIEnv* env, jobject thiz, jint type, jint durationMs) {
    const auto t = toneOf(env, thiz);
    if (!t) {
        jniThrowException(env, "java/lang/RuntimeException", "Method called after release()");
        return JNI_FALSE;
    }
    const ToneDef* def = nullptr;
    for (const ToneDef& d : kTones) {
        if (d.type == type) def = &d;
    }
    if (!def) return JNI_FALSE;  // a tone this generator does not have
    std::lock_guard<std::mutex> control(t->control);
    if (t->released) return JNI_FALSE;
    toneStopThread(t);
    andruna_audio_stop_now(t->h);
    andruna_audio_flush(t->h);
    t->def = def;
    t->durationMs = durationMs;
    t->run = true;
    if (pthread_create(&t->thread, nullptr, toneMain, t) != 0) {
        t->run = false;
        return JNI_FALSE;
    }
    t->joinable = true;
    return JNI_TRUE;
}

void toneStop(JNIEnv* env, jobject thiz) {
    const auto t = toneOf(env, thiz);
    if (!t) {
        jniThrowException(env, "java/lang/RuntimeException", "Method called after release()");
        return;
    }
    std::lock_guard<std::mutex> control(t->control);
    toneStopThread(t);
}

jint toneSession(JNIEnv* env, jobject thiz) {
    const auto t = toneOf(env, thiz);
    if (!t) {
        jniThrowException(env, "java/lang/RuntimeException", "Method called after release()");
        return 0;
    }
    return t->session;
}


// ---- android.media.AudioRecord
//
// The default microphone, captured by sysd after the package's
// RECORD_AUDIO check (ADR 0134): without the permission the host refuses
// the open and native_setup fails as Android's does when the record
// cannot be created (STATE_UNINITIALIZED).

constexpr const char* kRecordTag = "AudioRecord-JNI";
constexpr jint TIMEBASE_BOOTTIME = 1;

struct Record {
    uint64_t h = 0;
    andruna_audio_info info{};
    jobject weakRef = nullptr;  // global: the WeakReference<AudioRecord>
    int frameBytes = 0;
    std::atomic<int32_t> marker{0};
    std::atomic<int32_t> period{0};
    // Frames read before the last start: the record's position counts
    // from its creation.
    uint64_t posBase = 0;
};

jfieldID gRecordField;    // AudioRecord.mNativeAudioRecordHandle
jfieldID gTsFrame;        // AudioTimestamp.framePosition
jfieldID gTsTime;         // AudioTimestamp.nanoTime

andruna::Held<Record> recordOf(JNIEnv* env, jobject thiz) {
    return andruna::heldOf<Record>(env, thiz, gRecordField);
}

andruna::Held<Record> needRecord(JNIEnv* env, jobject thiz) {
    auto r = recordOf(env, thiz);
    if (!r) {
        jniThrowException(env, "java/lang/IllegalStateException",
                          "Unable to retrieve AudioRecord pointer");
    }
    return r;
}

struct andruna_audio_status recordStatus(Record* r) {
    struct andruna_audio_status s{};
    s.size = sizeof(s);
    if (andruna_audio_status(r->h, &s) != 0) memset(&s, 0, sizeof(s));
    return s;
}

jint arSetup(JNIEnv* env, jobject thiz, jobject weakThis, jobject, jintArray jRate,
             jobject channelMasks, jint audioFormat, jint bufferBytes, jintArray jSession,
             jobject, jlong nativeRecord, jint, jint) {
    if (nativeRecord != 0) {
        __android_log_print(ANDROID_LOG_WARN, kRecordTag, "native-record records are not supported");
        return SETUP_NATIVEINITFAILED;
    }
    uint32_t enc = hostEncoding(audioFormat);
    if (enc == 0) return SETUP_INVALIDFORMAT;
    int channels = channelMasks ? env->GetIntField(channelMasks, gMasksCount) : 0;
    if (channels < 1 || channels > 8) return SETUP_INVALIDCHANNELMASK;
    if (jRate == nullptr || env->GetArrayLength(jRate) < 1 || jSession == nullptr ||
        env->GetArrayLength(jSession) < 1) {
        return SETUP_NATIVEINITFAILED;
    }
    jint rate = 0;
    env->GetIntArrayRegion(jRate, 0, 1, &rate);
    int frameBytes = channels * bytesPerSample(enc);
    auto r = std::make_shared<Record>();
    r->frameBytes = frameBytes;
    andruna_audio_config c{};
    c.size = sizeof(c);
    c.direction = ANDRUNA_AUDIO_INPUT;
    c.sample_rate = uint32_t(rate > 0 ? rate : 0);
    c.channels = uint32_t(channels);
    c.encoding = enc;
    c.capacity_frames = bufferBytes > 0 ? uint32_t(bufferBytes / frameBytes) : 0;
    r->info.size = sizeof(r->info);
    int32_t e = andruna_audio_open(&c, &r->info, &r->h);
    if (e != 0) {
        __android_log_print(ANDROID_LOG_WARN, kRecordTag, "cannot open the audio input (error %d%s)",
                            e, e == -EACCES ? ": RECORD_AUDIO not granted" : "");
        return SETUP_NATIVEINITFAILED;
    }
    r->weakRef = env->NewGlobalRef(weakThis);
    jint actual = jint(r->info.sample_rate);
    env->SetIntArrayRegion(jRate, 0, 1, &actual);
    jint session = 0;
    env->GetIntArrayRegion(jSession, 0, 1, &session);
    if (session <= 0) {
        session = newSessionId();
        env->SetIntArrayRegion(jSession, 0, 1, &session);
    }
    andruna::setHeld(env, thiz, gRecordField, std::move(r));
    return SUCCESS;
}

void arRelease(JNIEnv* env, jobject thiz) {
    const auto r = andruna::takeHeld<Record>(env, thiz, gRecordField);
    if (!r) return;
    andruna_audio_close(r->h);
    if (r->weakRef) env->DeleteGlobalRef(r->weakRef);
    r->weakRef = nullptr;
}

jint arStart(JNIEnv* env, jobject thiz, jint, jint) {
    const auto r = needRecord(env, thiz);
    if (!r) return ERROR;
    int32_t e = andruna_audio_start(r->h);
    if (e == -ENODEV) return ERROR_DEAD_OBJECT;
    return e == 0 ? SUCCESS : ERROR;
}

void arStop(JNIEnv* env, jobject thiz) {
    const auto r = needRecord(env, thiz);
    if (r) andruna_audio_stop(r->h);
}

// Reads up to `bytes` bytes (whole frames) into `dst`; returns the bytes
// read or an AudioRecord error.
jint readBytes(Record* r, uint8_t* dst, size_t bytes, bool blocking) {
    size_t frames = bytes / size_t(r->frameBytes);
    if (frames == 0) return 0;
    int64_t n = andruna_audio_read(r->h, dst, uint32_t(frames), blocking ? -1 : 0);
    if (n < 0) return n == -ENODEV ? ERROR_DEAD_OBJECT : ERROR_INVALID_OPERATION;
    return jint(n * r->frameBytes);
}

template <typename Put>
jint readArray(JNIEnv* env, Record* r, size_t elemSize, jint offset, jint count, bool blocking,
               Put put) {
    if (offset < 0 || count < 0) return ERROR_BAD_VALUE;
    size_t chunkFrames = std::max<size_t>(1, 16384 / size_t(r->frameBytes));
    size_t frameElems = size_t(r->frameBytes) / elemSize;
    std::vector<uint8_t> buf(chunkFrames * size_t(r->frameBytes));
    size_t done = 0;
    size_t total = size_t(count) / frameElems * frameElems;
    while (done < total) {
        size_t elems = std::min(total - done, chunkFrames * frameElems);
        jint got = readBytes(r, buf.data(), elems * elemSize, blocking);
        if (got < 0) return done > 0 ? jint(done) : got;
        put(buf.data(), offset + jint(done), jint(size_t(got) / elemSize));
        if (env->ExceptionCheck()) return ERROR_BAD_VALUE;
        done += size_t(got) / elemSize;
        if (size_t(got) < elems * elemSize) break;
    }
    return jint(done);
}

jint arReadBytes(JNIEnv* env, jobject thiz, jbyteArray data, jint offset, jint size,
                 jboolean blocking) {
    const auto r = recordOf(env, thiz);
    if (!r) return ERROR_INVALID_OPERATION;
    if (!data) return ERROR_BAD_VALUE;
    return readArray(env, r, 1, offset, size, blocking, [&](uint8_t* src, jint off, jint n) {
        env->SetByteArrayRegion(data, off, n, reinterpret_cast<jbyte*>(src));
    });
}

jint arReadShorts(JNIEnv* env, jobject thiz, jshortArray data, jint offset, jint size,
                  jboolean blocking) {
    const auto r = recordOf(env, thiz);
    if (!r) return ERROR_INVALID_OPERATION;
    if (!data) return ERROR_BAD_VALUE;
    return readArray(env, r, 2, offset, size, blocking, [&](uint8_t* src, jint off, jint n) {
        env->SetShortArrayRegion(data, off, n, reinterpret_cast<jshort*>(src));
    });
}

jint arReadFloats(JNIEnv* env, jobject thiz, jfloatArray data, jint offset, jint size,
                  jboolean blocking) {
    const auto r = recordOf(env, thiz);
    if (!r) return ERROR_INVALID_OPERATION;
    if (!data) return ERROR_BAD_VALUE;
    return readArray(env, r, 4, offset, size, blocking, [&](uint8_t* src, jint off, jint n) {
        env->SetFloatArrayRegion(data, off, n, reinterpret_cast<jfloat*>(src));
    });
}

jint arReadBuffer(JNIEnv* env, jobject thiz, jobject buffer, jint size, jboolean blocking) {
    const auto r = recordOf(env, thiz);
    if (!r) return ERROR_INVALID_OPERATION;
    auto* p = static_cast<uint8_t*>(env->GetDirectBufferAddress(buffer));
    jlong cap = env->GetDirectBufferCapacity(buffer);
    if (!p || size < 0 || cap < 0) return ERROR_BAD_VALUE;
    return readBytes(r, p, std::min<size_t>(size_t(size), size_t(cap)), blocking);
}

jint arBufferSize(JNIEnv* env, jobject thiz) {
    const auto r = needRecord(env, thiz);
    return r ? jint(r->info.capacity_frames) : ERROR;
}

jint arSetMarker(JNIEnv* env, jobject thiz, jint m) {
    const auto r = needRecord(env, thiz);
    if (!r) return ERROR;
    r->marker = m;
    return SUCCESS;
}

jint arGetMarker(JNIEnv* env, jobject thiz) {
    const auto r = needRecord(env, thiz);
    return r ? r->marker.load() : ERROR;
}

jint arSetPeriod(JNIEnv* env, jobject thiz, jint p) {
    const auto r = needRecord(env, thiz);
    if (!r) return ERROR;
    r->period = p;
    return SUCCESS;
}

jint arGetPeriod(JNIEnv* env, jobject thiz) {
    const auto r = needRecord(env, thiz);
    return r ? r->period.load() : ERROR;
}

// The default input's rate (0 when there is none).
uint32_t defaultInputRate() {
    andruna_audio_device d[16];
    int n = andruna_audio_devices(d, 16);
    for (int i = 0; i < n && i < 16; i++) {
        if (d[i].input && d[i].is_default) return d[i].sample_rate;
    }
    return 0;
}

jint arMinBufferSize(JNIEnv*, jclass, jint rate, jint channels, jint format) {
    uint32_t enc = hostEncoding(format);
    if (enc == 0 || channels < 1 || channels > 8 || rate < 4000 || rate > 192000) {
        return ERROR_BAD_VALUE;
    }
    if (defaultInputRate() == 0) return ERROR;  // no input
    // Two 10 ms periods, as a shared-mode capture needs.
    return jint(uint32_t(rate) / 50 * uint32_t(channels) * uint32_t(bytesPerSample(enc)));
}

jboolean arSetInputDevice(JNIEnv* env, jobject thiz, jint id) {
    const auto r = needRecord(env, thiz);
    // Only the default input (streams follow it).
    return r && (id == 0 || uint32_t(id) == r->info.device_id) ? JNI_TRUE : JNI_FALSE;
}

jintArray arRoutedDevices(JNIEnv* env, jobject thiz) {
    const auto r = recordOf(env, thiz);
    struct andruna_audio_status s{};
    if (r) s = recordStatus(r);
    jint id = jint(s.device_id ? s.device_id : (r ? r->info.device_id : 0));
    jintArray a = env->NewIntArray(id ? 1 : 0);
    if (a && id) env->SetIntArrayRegion(a, 0, 1, &id);
    return a;
}

void arDeviceCallback(JNIEnv*, jobject) {}

jint arTimestamp(JNIEnv* env, jobject thiz, jobject out, jint timebase) {
    const auto r = needRecord(env, thiz);
    if (!r) return ERROR;
    if (!out) return ERROR_BAD_VALUE;
    struct andruna_audio_status s = recordStatus(r);
    if (s.position_ns == 0) return ERROR_INVALID_OPERATION;
    int64_t t = s.position_ns;
    if (timebase == TIMEBASE_BOOTTIME) {
        timespec b, m;
        clock_gettime(CLOCK_BOOTTIME, &b);
        clock_gettime(CLOCK_MONOTONIC, &m);
        t += (int64_t(b.tv_sec) - m.tv_sec) * 1000000000 + (b.tv_nsec - m.tv_nsec);
    }
    env->SetLongField(out, gTsFrame, jlong(s.position));
    env->SetLongField(out, gTsTime, jlong(t));
    return SUCCESS;
}

jint arActiveMicrophones(JNIEnv* env, jobject thiz, jobject) {
    // No microphone characteristics are known: the list stays empty.
    return needRecord(env, thiz) ? SUCCESS : ERROR;
}

jint arPortId(JNIEnv* env, jobject thiz) {
    const auto r = needRecord(env, thiz);
    return r ? jint(r->h & 0x7fffffff) : 0;
}

jint arMicDirection(JNIEnv* env, jobject thiz, jint) {
    // Windows offers no microphone direction or zoom.
    return needRecord(env, thiz) ? ERROR_INVALID_OPERATION : ERROR;
}

jint arMicZoom(JNIEnv* env, jobject thiz, jfloat) {
    return needRecord(env, thiz) ? ERROR_INVALID_OPERATION : ERROR;
}

void arLogSession(JNIEnv*, jobject, jstring) {}

jint arShareHistory(JNIEnv*, jobject, jstring, jlong) {
    return ERROR_INVALID_OPERATION;  // no shared capture history
}

jobject arMetrics(JNIEnv* env, jobject) {
    jclass c = env->FindClass("android/os/PersistableBundle");
    if (!c) return nullptr;
    jmethodID ctor = env->GetMethodID(c, "<init>", "()V");
    return ctor ? env->NewObject(c, ctor) : nullptr;
}

#define M(name, sig, fn) MAKE_JNI_NATIVE_METHOD(name, sig, fn)

const JNINativeMethod gAudioTrack[] = {
        M("native_is_direct_output_supported", "(IILjava/lang/Object;III)Z", atDirectSupported),
        M("native_start", "()V", atStart),
        M("native_stop", "()V", atStop),
        M("native_pause", "()V", atPause),
        M("native_flush", "()V", atFlush),
        M("native_setup",
          "(Ljava/lang/Object;Ljava/lang/Object;[ILjava/lang/Object;III[ILandroid/os/Parcel;"
          "JZILjava/lang/Object;Ljava/lang/String;Ljava/lang/String;)I",
          atSetup),
        M("native_finalize", "()V", atRelease),
        M("native_release", "()V", atRelease),
        M("native_write_byte", "([BIIIZ)I", atWriteBytes),
        M("native_write_native_bytes", "(Ljava/nio/ByteBuffer;IIIZ)I", atWriteBuffer),
        M("native_write_short", "([SIIIZ)I", atWriteShorts),
        M("native_write_float", "([FIIIZ)I", atWriteFloats),
        M("native_setVolume", "(FF)V", atSetVolume),
        M("native_get_buffer_size_frames", "()I", atGetBufferSize),
        M("native_set_buffer_size_frames", "(I)I", atSetBufferSize),
        M("native_get_buffer_capacity_frames", "()I", atGetCapacity),
        M("native_set_playback_rate", "(I)I", atSetPlaybackRate),
        M("native_get_playback_rate", "()I", atGetPlaybackRate),
        M("native_set_playback_params", "(Landroid/media/PlaybackParams;)V", atSetPlaybackParams),
        M("native_get_playback_params", "()Landroid/media/PlaybackParams;", atGetPlaybackParams),
        M("native_set_marker_pos", "(I)I", atSetMarker),
        M("native_get_marker_pos", "()I", atGetMarker),
        M("native_set_pos_update_period", "(I)I", atSetPeriod),
        M("native_get_pos_update_period", "()I", atGetPeriod),
        M("native_get_written_frames_count", "()J", atWrittenFrames),
        M("native_set_position", "(I)I", atSetPosition),
        M("native_get_position", "()I", atGetPosition),
        M("native_get_latency", "()I", atGetLatency),
        M("native_get_underrun_count", "()I", atUnderruns),
        M("native_get_flags", "()I", atFlags),
        M("native_get_timestamp", "([J)I", atTimestamp),
        M("native_getMetrics", "()Landroid/os/PersistableBundle;", atMetrics),
        M("native_set_loop", "(III)I", atSetLoop),
        M("native_reload_static", "()I", atReloadStatic),
        M("native_get_output_sample_rate", "(I)I", atOutputSampleRate),
        M("native_get_min_buff_size", "(III)I", atMinBufferSize),
        M("native_setAuxEffectSendLevel", "(F)I", atAuxLevel),
        M("native_attachAuxEffect", "(I)I", atAuxEffect),
        M("native_setOutputDevice", "(I)Z", atSetOutputDevice),
        M("native_getRoutedDeviceIds", "()[I", atRoutedDevices),
        M("native_enableDeviceCallback", "()V", atEnableDeviceCallback),
        M("native_disableDeviceCallback", "()V", atDisableDeviceCallback),
        M("native_applyVolumeShaper",
          "(Landroid/media/VolumeShaper$Configuration;Landroid/media/VolumeShaper$Operation;)I",
          atVolumeShaper),
        M("native_getVolumeShaperState", "(I)Landroid/media/VolumeShaper$State;",
          atVolumeShaperState),
        M("native_setPresentation", "(II)I", atInvalidOperation_ii),
        M("native_getPortId", "()I", atPortId),
        M("native_set_delay_padding", "(II)V", atVoid_ii),
        M("native_set_audio_description_mix_level_db", "(F)I", atInvalidOperation_f),
        M("native_get_audio_description_mix_level_db", "([F)I", atInvalidOperation_F),
        M("native_set_dual_mono_mode", "(I)I", atInvalidOperation_i),
        M("native_get_dual_mono_mode", "([I)I", atInvalidOperation_I),
        M("native_setLogSessionId", "(Ljava/lang/String;)V", atVoid_s),
        M("native_setPlayerIId", "(I)V", atVoid_i),
        M("native_setStartThresholdInFrames", "(I)I", atSetStartThreshold),
        M("native_getStartThresholdInFrames", "()I", atGetStartThreshold),
        M("native_flushFromFrame", "(IJ)J", atFlushFromFrame),
        M("native_getFlushWrittenFramesFromPositionSupport",
          "(IILandroid/media/AudioFormat$ChannelMasks;Landroid/media/AudioAttributes;)I",
          atFlushFromFrameSupport),
};

const JNINativeMethod gAudioRecord[] = {
        M("native_start", "(II)I", arStart),
        M("native_stop", "()V", arStop),
        M("native_setup",
          "(Ljava/lang/Object;Ljava/lang/Object;[ILjava/lang/Object;II[ILandroid/os/Parcel;JII)I",
          arSetup),
        M("native_finalize", "()V", arRelease),
        M("native_release", "()V", arRelease),
        M("native_read_in_byte_array", "([BIIZ)I", arReadBytes),
        M("native_read_in_short_array", "([SIIZ)I", arReadShorts),
        M("native_read_in_float_array", "([FIIZ)I", arReadFloats),
        M("native_read_in_direct_buffer", "(Ljava/lang/Object;IZ)I", arReadBuffer),
        M("native_get_buffer_size_in_frames", "()I", arBufferSize),
        M("native_set_marker_pos", "(I)I", arSetMarker),
        M("native_get_marker_pos", "()I", arGetMarker),
        M("native_set_pos_update_period", "(I)I", arSetPeriod),
        M("native_get_pos_update_period", "()I", arGetPeriod),
        M("native_get_min_buff_size", "(III)I", arMinBufferSize),
        M("native_getMetrics", "()Landroid/os/PersistableBundle;", arMetrics),
        M("native_setInputDevice", "(I)Z", arSetInputDevice),
        M("native_getRoutedDeviceIds", "()[I", arRoutedDevices),
        M("native_enableDeviceCallback", "()V", arDeviceCallback),
        M("native_disableDeviceCallback", "()V", arDeviceCallback),
        M("native_get_timestamp", "(Landroid/media/AudioTimestamp;I)I", arTimestamp),
        M("native_get_active_microphones", "(Ljava/util/ArrayList;)I", arActiveMicrophones),
        M("native_getPortId", "()I", arPortId),
        M("native_set_preferred_microphone_direction", "(I)I", arMicDirection),
        M("native_set_preferred_microphone_field_dimension", "(F)I", arMicZoom),
        M("native_setLogSessionId", "(Ljava/lang/String;)V", arLogSession),
        M("native_shareAudioHistory", "(Ljava/lang/String;J)I", arShareHistory),
};

const JNINativeMethod gAudioSystem[] = {
        M("getPrimaryOutputSamplingRate", "()I", asPrimaryRate),
        M("getParameters", "(Ljava/lang/String;)Ljava/lang/String;", asGetParameters),
        M("getPrimaryOutputFrameCount", "()I", asPrimaryFrameCount),
        M("getOutputLatency", "(I)I", asOutputLatency),
        M("newAudioSessionId", "()I", asNewSessionId),
        M("isStreamActive", "(II)Z", asStreamActive),
        M("getMasterVolume", "()F", asMasterVolume),
        M("getMasterMute", "()Z", asMasterMute),
        M("setMasterMute", "(Z)I", asSetMasterMute),
        M("setMasterVolume", "(F)I", asSetMasterVolume),
        M("listAudioPorts", "(Ljava/util/ArrayList;[I)I", asListPorts),
        M("listAudioPatches", "(Ljava/util/ArrayList;[I)I", asListPatches),
        M("getDeviceConnectionState", "(ILjava/lang/String;)I", asDeviceConnectionState),
};

const JNINativeMethod gPortEventsM[] = {
        M("native_setup", "(Ljava/lang/Object;)V", portEventsSetup),
        M("native_finalize", "()V", portEventsFinalize),
};

const JNINativeMethod gToneGenerator[] = {
        M("startTone", "(II)Z", toneStart),
        M("stopTone", "()V", toneStop),
        M("getAudioSessionId", "()I", toneSession),
        M("release", "()V", toneRelease),
        M("native_setup", "(IILjava/lang/String;)V", toneSetup),
        M("native_finalize", "()V", toneRelease),
};

#undef M

bool lookups(JNIEnv* env) {
    jclass track = env->FindClass("android/media/AudioTrack");
    jclass masks = env->FindClass("android/media/AudioFormat$ChannelMasks");
    jclass attrs = env->FindClass("android/media/AudioAttributes");
    jclass ports = env->FindClass("android/media/AudioPortEventHandler");
    jclass tone = env->FindClass("android/media/ToneGenerator");
    jclass record = env->FindClass("android/media/AudioRecord");
    jclass ts = env->FindClass("android/media/AudioTimestamp");
    if (!track || !masks || !attrs || !ports || !tone || !record || !ts) {
        env->ExceptionClear();
        return false;
    }
    gTrackClass = static_cast<jclass>(env->NewGlobalRef(track));
    gTrackField = env->GetFieldID(track, "mNativeTrackInJavaObj", "J");
    gTrackPost = env->GetStaticMethodID(track, "postEventFromNative",
                                        "(Ljava/lang/Object;IIILjava/lang/Object;)V");
    gMasksCount = env->GetFieldID(masks, "mChannelCount", "I");
    gAttrFlags = env->GetFieldID(attrs, "mFlags", "I");
    gPortHandlerClass = static_cast<jclass>(env->NewGlobalRef(ports));
    gPortPost = env->GetStaticMethodID(ports, "postEventFromNative",
                                       "(Ljava/lang/Object;IIILjava/lang/Object;)V");
    gToneField = env->GetFieldID(tone, "mNativeContext", "J");
    gRecordField = env->GetFieldID(record, "mNativeAudioRecordHandle", "J");
    gTsFrame = env->GetFieldID(ts, "framePosition", "J");
    gTsTime = env->GetFieldID(ts, "nanoTime", "J");
    if (env->ExceptionCheck() || !gTrackField || !gTrackPost || !gMasksCount || !gAttrFlags ||
        !gPortPost || !gToneField || !gRecordField || !gTsFrame || !gTsTime) {
        env->ExceptionClear();
        return false;
    }
    return true;
}

struct Table {
    const char* cls;
    const JNINativeMethod* methods;
    int count;
};

#define T(cls, arr) {cls, arr, static_cast<int>(sizeof(arr) / sizeof(arr[0]))}
const Table gTables[] = {
        T("android/media/AudioTrack", gAudioTrack),
        T("android/media/AudioRecord", gAudioRecord),
        T("android/media/AudioSystem", gAudioSystem),
        T("android/media/AudioPortEventHandler", gPortEventsM),
        T("android/media/ToneGenerator", gToneGenerator),
};
#undef T

}  // namespace

int register_andruna_audio_wasapi(JNIEnv* env) {
    if (!andruna_audio_available()) {
        // No host audio (a guest run outside andruna-app): audio_none.cpp's
        // natives stay.
        return 0;
    }
    if (env->GetJavaVM(&gVm) != JNI_OK || !lookups(env)) {
        __android_log_print(ANDROID_LOG_WARN, kTag,
                            "audio classes changed; audio output natives not registered");
        return 0;
    }
    for (const Table& t : gTables) {
        for (int i = 0; i < t.count; i++) {
            andrunaRegisterNatives(env, t.cls, &t.methods[i], 1);
        }
    }
    return 0;
}
