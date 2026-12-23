// Andruna: libsoundpool.so, android.media.SoundPool's natives, on the
// host's decoders and WASAPI output (ADR 0114; aosp/guest/media/
// andruna_audio.h).
//
//   _load      reads the file range from the descriptor and decodes it on
//              the pool's loader thread (Media Foundation on the host: WAV,
//              MP3, AAC, FLAC, Ogg where Windows has the decoder), then
//              reports SAMPLE_LOADED with status 0, or with a failure
//              status (-EOPNOTSUPP: a format this Windows cannot decode,
//              -EINVAL: not a sound), through
//              postEventFromNative, as Android does
//   _play      starts a stream of a loaded sound: volume, loop (-1 for
//              ever), rate (0.5 to 2.0, by linear interpolation) and
//              priority; when maxStreams play, the lowest-priority oldest
//              stream is stopped for a new one of the same or a higher
//              priority, otherwise the play fails (0)
//   streams    pause, resume, stop, volume, rate, loop, priority, mute,
//              autoPause, autoResume
//
// A pool mixes its streams itself into one low-latency output stream of
// the host, opened at the first play and paused while nothing plays, as
// Android's SoundPool mixes its streams onto its own tracks. Without the
// host's audio functions every load fails, as on a device without output.

#include <errno.h>
#include <fcntl.h>
#include <jni.h>
#include <math.h>
#include <nativehelper/JNIHelp.h>
#include <nativehelper/jni_macros.h>
#include <pthread.h>
#include <stdint.h>
#include <string.h>
#include <unistd.h>

#include <android/log.h>

#include <algorithm>
#include <condition_variable>
#include <deque>
#include <map>
#include <memory>
#include <mutex>
#include <vector>

#include "andruna_audio.h"
#include "native_held.h"

namespace {

constexpr const char* kTag = "SoundPool-JNI";
constexpr jint kSampleLoaded = 1;  // SoundPool.SAMPLE_LOADED
constexpr jint kNoInit = -ENODEV;  // status_t NO_INIT
// The longest sound a pool keeps: 60 s at 48 kHz stereo (Android limits a
// sound to its shared memory).
constexpr uint64_t kMaxFrames = 48000 * 60;

jfieldID gNativeContext;
jfieldID gDescriptor;  // java.io.FileDescriptor.descriptor
jmethodID gPostEvent;
JavaVM* gVm;

struct Sound {
    int32_t id = 0;
    std::vector<int16_t> pcm;
    uint32_t rate = 0;
    uint32_t channels = 0;
    uint64_t frames = 0;
    bool loaded = false;
    // Why the load failed: a negative errno (EOPNOTSUPP: a format this
    // Windows has no decoder for; EINVAL: not a sound), reported as the
    // load's status.
    int32_t status = -EIO;
};

struct Voice {
    int32_t stream = 0;
    std::shared_ptr<Sound> sound;
    double pos = 0;
    float rate = 1.0f;
    float left = 1.0f, right = 1.0f;
    int32_t loop = 0;
    int32_t priority = 0;
    uint64_t order = 0;
    bool paused = false;
    bool autoPaused = false;
};

struct Load {
    int32_t id;
    int fd;
    int64_t offset;
    int64_t length;
};

struct Pool {
    ~Pool() {
        JNIEnv* env = nullptr;
        if (gVm->GetEnv(reinterpret_cast<void**>(&env), JNI_VERSION_1_6) == JNI_OK && weakThis) {
            env->DeleteWeakGlobalRef(weakThis);
        }
    }

    std::mutex mu;
    std::condition_variable cv;
    int32_t maxStreams = 1;
    jobject weakThis = nullptr;  // global weak reference to the SoundPool
    int32_t nextSound = 0;
    int32_t nextStream = 0;
    uint64_t order = 0;
    std::map<int32_t, std::shared_ptr<Sound>> sounds;
    std::vector<Voice> voices;
    bool muted = false;
    bool quit = false;
    // Loader.
    std::deque<Load> loads;
    pthread_t loader{};
    bool loaderRunning = false;
    // Mixer.
    pthread_t mixer{};
    bool mixerRunning = false;
    uint64_t h = 0;
    uint32_t outRate = 0;
};

andruna::Held<Pool> pool(JNIEnv* env, jobject thiz) {
    return andruna::heldOf<Pool>(env, thiz, gNativeContext);
}

void post(JNIEnv* env, Pool* p, jint id, jint status) {
    jobject strong = env->NewLocalRef(p->weakThis);
    if (!strong) return;
    env->CallVoidMethod(strong, gPostEvent, kSampleLoaded, id, status, nullptr);
    if (env->ExceptionCheck()) env->ExceptionClear();
    env->DeleteLocalRef(strong);
}

std::shared_ptr<Sound> decodeFd(const Load& l) {
    auto s = std::make_shared<Sound>();
    s->id = l.id;
    if (l.length <= 0 || l.length > (int64_t(256) << 20)) return s;
    std::vector<uint8_t> bytes(size_t(l.length));
    size_t done = 0;
    while (done < bytes.size()) {
        ssize_t n = pread(l.fd, bytes.data() + done, bytes.size() - done, l.offset + off_t(done));
        if (n <= 0) break;
        done += size_t(n);
    }
    if (done != bytes.size()) return s;
    andruna_audio_pcm pcm{};
    pcm.size = sizeof(pcm);
    int32_t r = andruna_audio_decode(bytes.data(), bytes.size(), kMaxFrames, &pcm);
    if (r != 0) {
        __android_log_print(ANDROID_LOG_WARN, kTag, "sound %d not loaded: %s (%d)", l.id,
                            r == -EOPNOTSUPP ? "Windows has no decoder for its format"
                                             : "not a sound file",
                            r);
        s->status = r;
        return s;
    }
    s->rate = pcm.sample_rate;
    s->channels = pcm.channels;
    s->frames = pcm.frames;
    s->pcm.assign(pcm.data, pcm.data + pcm.frames * pcm.channels);
    andruna_audio_pcm_free(pcm.token);
    s->loaded = s->frames > 0;
    s->status = s->loaded ? 0 : -EINVAL;
    return s;
}

void* loaderMain(void* arg) {
    Pool* p = static_cast<Pool*>(arg);
    JNIEnv* env = nullptr;
    JavaVMAttachArgs a{JNI_VERSION_1_6, "SoundPoolLoader", nullptr};
    if (gVm->AttachCurrentThread(&env, &a) != JNI_OK) return nullptr;
    for (;;) {
        Load l;
        {
            std::unique_lock<std::mutex> g(p->mu);
            p->cv.wait(g, [&] { return p->quit || !p->loads.empty(); });
            if (p->quit) break;
            l = p->loads.front();
            p->loads.pop_front();
        }
        std::shared_ptr<Sound> s = decodeFd(l);
        close(l.fd);
        bool ok = s->loaded;
        int32_t status = s->status;
        {
            std::lock_guard<std::mutex> g(p->mu);
            auto it = p->sounds.find(l.id);
            if (it == p->sounds.end()) continue;  // unloaded meanwhile
            it->second = s;
        }
        post(env, p, l.id, ok ? 0 : status);
    }
    gVm->DetachCurrentThread();
    return nullptr;
}

// Mixes `frames` stereo float frames of the playing voices into `out`.
// Called with the pool's lock held.
void mix(Pool* p, float* out, uint32_t frames) {
    memset(out, 0, sizeof(float) * 2 * frames);
    for (auto it = p->voices.begin(); it != p->voices.end();) {
        Voice& v = *it;
        if (v.paused || v.autoPaused) {
            ++it;
            continue;
        }
        const Sound& s = *v.sound;
        const double step = double(s.rate) * v.rate / p->outRate;
        const float gl = p->muted ? 0.0f : v.left;
        const float gr = p->muted ? 0.0f : v.right;
        bool ended = false;
        for (uint32_t i = 0; i < frames; i++) {
            if (v.pos >= double(s.frames)) {
                if (v.loop != 0) {
                    if (v.loop > 0) v.loop--;
                    v.pos -= double(s.frames);
                } else {
                    ended = true;
                    break;
                }
            }
            uint64_t k = uint64_t(v.pos);
            double f = v.pos - double(k);
            uint64_t k1 = k + 1 < s.frames ? k + 1 : (v.loop != 0 ? 0 : k);
            float l, r;
            if (s.channels == 1) {
                l = r = float(s.pcm[k] * (1 - f) + s.pcm[k1] * f) * (1.0f / 32768.0f);
            } else {
                const int16_t* a = &s.pcm[k * s.channels];
                const int16_t* b = &s.pcm[k1 * s.channels];
                l = float(a[0] * (1 - f) + b[0] * f) * (1.0f / 32768.0f);
                r = float(a[1] * (1 - f) + b[1] * f) * (1.0f / 32768.0f);
            }
            out[2 * i] += l * gl;
            out[2 * i + 1] += r * gr;
            v.pos += step;
        }
        if (ended) {
            it = p->voices.erase(it);
        } else {
            ++it;
        }
    }
    for (uint32_t i = 0; i < 2 * frames; i++) out[i] = std::clamp(out[i], -1.0f, 1.0f);
}

bool anyPlaying(Pool* p) {
    for (const Voice& v : p->voices) {
        if (!v.paused && !v.autoPaused) return true;
    }
    return false;
}

void* mixerMain(void* arg) {
    Pool* p = static_cast<Pool*>(arg);
    std::vector<float> buf;
    bool started = false;
    for (;;) {
        {
            std::unique_lock<std::mutex> g(p->mu);
            if (!anyPlaying(p) && started) {
                // Play out what is queued, then rest until the next play.
                andruna_audio_stop(p->h);
                started = false;
            }
            p->cv.wait(g, [&] { return p->quit || anyPlaying(p); });
            if (p->quit) break;
        }
        if (!started) {
            andruna_audio_start(p->h);
            started = true;
        }
        int64_t n = andruna_audio_wait(p->h, 1, 20000000);
        if (n < 0) {
            usleep(10000);  // the output went away; streams keep their place
            continue;
        }
        if (n == 0) continue;
        uint32_t frames = uint32_t(std::min<int64_t>(n, 4096));
        buf.resize(size_t(frames) * 2);
        {
            std::lock_guard<std::mutex> g(p->mu);
            mix(p, buf.data(), frames);
        }
        andruna_audio_write(p->h, buf.data(), frames, 100000000);
    }
    andruna_audio_stop_now(p->h);
    return nullptr;
}

// Opens the pool's output and starts its mixer (the first play).
bool ensureMixer(Pool* p) {
    if (p->mixerRunning) return true;
    andruna_audio_config c{};
    c.size = sizeof(c);
    c.direction = ANDRUNA_AUDIO_OUTPUT;
    c.channels = 2;
    c.encoding = ANDRUNA_AUDIO_PCM_FLOAT;
    c.flags = ANDRUNA_AUDIO_LOW_LATENCY;
    andruna_audio_info info{};
    info.size = sizeof(info);
    if (andruna_audio_open(&c, &info, &p->h) != 0) return false;
    // Two periods ahead of the endpoint: sounds start within 20 ms and the
    // mixer has a period of slack.
    andruna_audio_set_buffer(p->h, 2 * info.burst_frames);
    p->outRate = info.sample_rate;
    if (pthread_create(&p->mixer, nullptr, mixerMain, p) != 0) {
        andruna_audio_close(p->h);
        return false;
    }
    p->mixerRunning = true;
    return true;
}

jint setup(JNIEnv* env, jobject thiz, jint maxStreams, jobject, jstring) {
    auto held = std::make_shared<Pool>();
    Pool* p = held.get();
    p->maxStreams = std::max<jint>(1, maxStreams);
    p->weakThis = env->NewWeakGlobalRef(thiz);
    if (andruna_audio_available() && andruna_audio_decode && andruna_audio_pcm_free) {
        if (pthread_create(&p->loader, nullptr, loaderMain, p) == 0) p->loaderRunning = true;
    }
    andruna::setHeld(env, thiz, gNativeContext, std::move(held));
    return 0;
}

void release(JNIEnv* env, jobject thiz) {
    const auto p = andruna::takeHeld<Pool>(env, thiz, gNativeContext);
    if (!p) return;
    {
        std::lock_guard<std::mutex> g(p->mu);
        p->quit = true;
    }
    p->cv.notify_all();
    if (p->loaderRunning) pthread_join(p->loader, nullptr);
    if (p->mixerRunning) {
        pthread_join(p->mixer, nullptr);
        andruna_audio_close(p->h);
    }
    for (const Load& l : p->loads) close(l.fd);
}

jint load(JNIEnv* env, jobject thiz, jobject fileDescriptor, jlong offset, jlong length, jint) {
    const auto p = pool(env, thiz);
    if (!p) return 0;
    int32_t id;
    {
        std::lock_guard<std::mutex> g(p->mu);
        p->nextSound = p->nextSound == INT32_MAX ? 1 : p->nextSound + 1;
        id = p->nextSound;
        p->sounds[id] = std::make_shared<Sound>();
    }
    int fd = fileDescriptor ? env->GetIntField(fileDescriptor, gDescriptor) : -1;
    int dup = fd >= 0 ? fcntl(fd, F_DUPFD_CLOEXEC, 0) : -1;
    if (!p->loaderRunning || dup < 0) {
        if (dup >= 0) close(dup);
        __android_log_print(ANDROID_LOG_WARN, kTag, "sound %d not loaded: no audio output", id);
        post(env, p, id, kNoInit);
        return id;
    }
    {
        std::lock_guard<std::mutex> g(p->mu);
        if (p->quit) {
            close(dup);
            return id;
        }
        p->loads.push_back(Load{id, dup, int64_t(offset), int64_t(length)});
    }
    p->cv.notify_all();
    return id;
}

jboolean unload(JNIEnv* env, jobject thiz, jint id) {
    const auto p = pool(env, thiz);
    if (!p) return JNI_FALSE;
    std::lock_guard<std::mutex> g(p->mu);
    // Streams of the sound keep their reference and play out.
    return p->sounds.erase(id) > 0 ? JNI_TRUE : JNI_FALSE;
}

jint play(JNIEnv* env, jobject thiz, jint soundId, jfloat left, jfloat right, jint priority,
          jint loop, jfloat rate, jint) {
    const auto p = pool(env, thiz);
    if (!p) return 0;
    std::unique_lock<std::mutex> g(p->mu);
    auto it = p->sounds.find(soundId);
    if (p->quit || it == p->sounds.end() || !it->second->loaded) return 0;
    if (!p->mixerRunning && !ensureMixer(p)) return 0;
    if (int32_t(p->voices.size()) >= p->maxStreams) {
        // Steal the lowest-priority, oldest stream, if the new one may.
        auto victim = std::min_element(p->voices.begin(), p->voices.end(),
                                       [](const Voice& a, const Voice& b) {
                                           return a.priority != b.priority ? a.priority < b.priority
                                                                           : a.order < b.order;
                                       });
        if (victim == p->voices.end() || victim->priority > priority) return 0;
        p->voices.erase(victim);
    }
    Voice v;
    v.stream = p->nextStream = p->nextStream == INT32_MAX ? 1 : p->nextStream + 1;
    v.sound = it->second;
    v.left = std::clamp(left, 0.0f, 1.0f);
    v.right = std::clamp(right, 0.0f, 1.0f);
    v.priority = priority;
    v.loop = loop;
    v.rate = std::clamp(rate, 0.5f, 2.0f);
    v.order = ++p->order;
    p->voices.push_back(v);
    jint stream = v.stream;
    g.unlock();
    p->cv.notify_all();
    return stream;
}

template <typename F>
void withVoice(JNIEnv* env, jobject thiz, jint stream, F f) {
    const auto p = pool(env, thiz);
    if (!p) return;
    {
        std::lock_guard<std::mutex> g(p->mu);
        for (auto it = p->voices.begin(); it != p->voices.end(); ++it) {
            if (it->stream == stream) {
                if (!f(*it)) p->voices.erase(it);
                break;
            }
        }
    }
    p->cv.notify_all();
}

void pauseStream(JNIEnv* env, jobject thiz, jint s) {
    withVoice(env, thiz, s, [](Voice& v) { v.paused = true; return true; });
}

void resumeStream(JNIEnv* env, jobject thiz, jint s) {
    withVoice(env, thiz, s, [](Voice& v) { v.paused = false; return true; });
}

void stopStream(JNIEnv* env, jobject thiz, jint s) {
    withVoice(env, thiz, s, [](Voice&) { return false; });
}

void setVolume(JNIEnv* env, jobject thiz, jint s, jfloat l, jfloat r) {
    withVoice(env, thiz, s, [&](Voice& v) {
        v.left = std::clamp(l, 0.0f, 1.0f);
        v.right = std::clamp(r, 0.0f, 1.0f);
        return true;
    });
}

void setPriority(JNIEnv* env, jobject thiz, jint s, jint priority) {
    withVoice(env, thiz, s, [&](Voice& v) { v.priority = priority; return true; });
}

void setLoop(JNIEnv* env, jobject thiz, jint s, jint loop) {
    withVoice(env, thiz, s, [&](Voice& v) { v.loop = loop; return true; });
}

void setRate(JNIEnv* env, jobject thiz, jint s, jfloat rate) {
    withVoice(env, thiz, s, [&](Voice& v) { v.rate = std::clamp(rate, 0.5f, 2.0f); return true; });
}

void autoPause(JNIEnv* env, jobject thiz) {
    const auto p = pool(env, thiz);
    if (!p) return;
    std::lock_guard<std::mutex> g(p->mu);
    for (Voice& v : p->voices) {
        if (!v.paused) v.autoPaused = true;
    }
}

void autoResume(JNIEnv* env, jobject thiz) {
    const auto p = pool(env, thiz);
    if (!p) return;
    {
        std::lock_guard<std::mutex> g(p->mu);
        for (Voice& v : p->voices) v.autoPaused = false;
    }
    p->cv.notify_all();
}

void mute(JNIEnv* env, jobject thiz, jboolean m) {
    const auto p = pool(env, thiz);
    if (!p) return;
    std::lock_guard<std::mutex> g(p->mu);
    p->muted = m;
}

const JNINativeMethod kMethods[] = {
        MAKE_JNI_NATIVE_METHOD("_load", "(Ljava/io/FileDescriptor;JJI)I", load),
        MAKE_JNI_NATIVE_METHOD("unload", "(I)Z", unload),
        MAKE_JNI_NATIVE_METHOD("_play", "(IFFIIFI)I", play),
        MAKE_JNI_NATIVE_METHOD("pause", "(I)V", pauseStream),
        MAKE_JNI_NATIVE_METHOD("resume", "(I)V", resumeStream),
        MAKE_JNI_NATIVE_METHOD("autoPause", "()V", autoPause),
        MAKE_JNI_NATIVE_METHOD("autoResume", "()V", autoResume),
        MAKE_JNI_NATIVE_METHOD("stop", "(I)V", stopStream),
        MAKE_JNI_NATIVE_METHOD("_setVolume", "(IFF)V", setVolume),
        MAKE_JNI_NATIVE_METHOD("_mute", "(Z)V", mute),
        MAKE_JNI_NATIVE_METHOD("setPriority", "(II)V", setPriority),
        MAKE_JNI_NATIVE_METHOD("setLoop", "(II)V", setLoop),
        MAKE_JNI_NATIVE_METHOD("setRate", "(IF)V", setRate),
        MAKE_JNI_NATIVE_METHOD("native_setup", "(ILjava/lang/Object;Ljava/lang/String;)I", setup),
        MAKE_JNI_NATIVE_METHOD("native_release", "()V", release),
};

}  // namespace

extern "C" jint JNI_OnLoad(JavaVM* vm, void*) {
    JNIEnv* env = nullptr;
    if (vm->GetEnv(reinterpret_cast<void**>(&env), JNI_VERSION_1_4) != JNI_OK) {
        return JNI_ERR;
    }
    gVm = vm;
    jclass cls = env->FindClass("android/media/SoundPool");
    if (cls == nullptr) {
        __android_log_print(ANDROID_LOG_ERROR, kTag, "android/media/SoundPool not found");
        return JNI_ERR;
    }
    gNativeContext = env->GetFieldID(cls, "mNativeContext", "J");
    jclass fdClass = env->FindClass("java/io/FileDescriptor");
    gDescriptor = fdClass ? env->GetFieldID(fdClass, "descriptor", "I") : nullptr;
    if (gDescriptor == nullptr) {
        env->ExceptionClear();
        return JNI_ERR;
    }
    gPostEvent = env->GetMethodID(cls, "postEventFromNative", "(IIILjava/lang/Object;)V");
    if (gNativeContext == nullptr || gPostEvent == nullptr ||
        env->RegisterNatives(cls, kMethods, sizeof(kMethods) / sizeof(kMethods[0])) < 0) {
        __android_log_print(ANDROID_LOG_ERROR, kTag, "SoundPool natives not registered");
        return JNI_ERR;
    }
    env->DeleteLocalRef(cls);
    return JNI_VERSION_1_4;
}
