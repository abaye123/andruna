// Andruna: android.media.MediaCodec's and MediaCodecList's natives on the
// host's codecs (ADR 0150, ADR 0258; aosp/guest/media/andruna_codec.h).
//
//   MediaCodecList   the decoders this PC has (Media Foundation's and those
//                    in the process) and Windows' H.264 and AAC encoders,
//                    with their profiles and capability details
//   MediaCodec       decoders and encoders by name or type (no codec for the type:
//                    IllegalArgumentException, NAME_NOT_FOUND, as Android;
//                    a listed codec that cannot be made: IOException);
//                    synchronous and callback modes; input and output
//                    buffers in this library's memory, as direct
//                    ByteBuffers, raw video also as Images; an encoder's
//                    setParameters (key frame, bit rate); video output as NV12 ByteBuffers or drawn
//                    to a Surface (converted and copied through
//                    ANativeWindow_lock; quality debt); audio output as
//                    16-bit PCM
//
// - input surface    an encoder's pictures drawn by the camera or OpenGL
//                    (media/input_surface.h).
//
// Not here, failing as on a device without them: secure
// (DRM) input, the block model (LinearBlock, HardwareBuffer), tunneling, frame-rendered callbacks, vendor parameters.

#include <errno.h>
#include <jni.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#include <android/log.h>

#include <algorithm>
#include <atomic>
#include <condition_variable>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include "input_surface.h"
#include "media_common.h"
#include "native_held.h"

namespace andruna_media {
namespace {

constexpr const char* kTag = "MediaCodec-JNI";

// MediaCodec's constants.
constexpr jint INFO_TRY_AGAIN_LATER = -1;
constexpr jint INFO_OUTPUT_FORMAT_CHANGED = -2;
constexpr jint INFO_OUTPUT_BUFFERS_CHANGED = -3;
constexpr jint EVENT_CALLBACK = 1;
constexpr jint CB_INPUT_AVAILABLE = 1;
constexpr jint CB_OUTPUT_AVAILABLE = 2;
constexpr jint CB_ERROR = 3;
constexpr jint CB_OUTPUT_FORMAT_CHANGED = 4;
constexpr jint CONFIGURE_FLAG_ENCODE = 1;
constexpr jint CONFIGURE_FLAG_USE_BLOCK_MODEL = 2;
constexpr jint ACTION_CODE_FATAL = 2;
constexpr jint COLOR_FormatSurface = 0x7F000789;
constexpr jint COLOR_FormatYUV420Flexible = 0x7F420888;
constexpr jint COLOR_FormatYUV420Planar = 19;
constexpr jint COLOR_FormatYUV420PackedPlanar = 20;
constexpr jint COLOR_FormatYUV420SemiPlanar = 21;

constexpr int kInputSlots = 8;
constexpr int kOutputSlots = 8;
// Inputs the host may hold undecoded before no input slot is offered.
constexpr uint32_t kMaxPending = 4;

jfieldID gContext;
jmethodID gPostEvent;
jclass gBufferInfoClass;
jmethodID gBufferInfoCtor;
jmethodID gBufferInfoSet;
jclass gCodecExceptionClass;
jmethodID gCodecExceptionCtor;
jmethodID gBufferLimit;

struct Slot {
    Bytes mem;
    bool client = false;  // dequeued by the app
    uint32_t size = 0;
    uint32_t flags = 0;
    int64_t timeUs = 0;
};

struct Codec {
    // Held by what starts and stops the pump, which waits for it without
    // `mu`; taken before `mu`.
    std::mutex control;
    std::mutex mu;
    uint64_t h = 0;
    jobject self = nullptr;  // weak global: the MediaCodec
    std::string name;
    bool video = false;
    bool encoder = false;
    bool configured = false;
    bool started = false;
    bool released = false;  // and then never configured again
    std::vector<Slot> in;
    std::vector<Slot> out;
    size_t inCapacity = 0;
    size_t outCapacity = 0;
    Bytes outFormat;
    bool formatPending = false;
    bool buffersChanged = false;
    bool buffersExposed = false;
    std::unique_ptr<VideoOut> surface;
    std::shared_ptr<InputSurface> input;  // in place of input buffers
    Bytes inFormat;
    // Callback mode.
    bool async = false;
    bool paused = false;  // flushed in callback mode: start() resumes
    std::thread pump;
    bool pumpQuit = false;
    std::condition_variable cv;
    bool errorPosted = false;
};

andruna::Held<Codec> need(JNIEnv* env, jobject thiz) {
    auto c = andruna::heldOf<Codec>(env, thiz, gContext);
    if (!c) throwIt(env, "java/lang/IllegalStateException", "released");
    return c;
}

void throwCodec(JNIEnv* env, int err, const char* msg) {
    if (env->ExceptionCheck()) return;
    jobject e = env->NewObject(gCodecExceptionClass, gCodecExceptionCtor, jint(err),
                               ACTION_CODE_FATAL, env->NewStringUTF(msg));
    if (e) env->Throw(static_cast<jthrowable>(e));
}

void post(JNIEnv* env, Codec* c, jint what, jint arg1, jint arg2, jobject obj) {
    jobject self = env->NewLocalRef(c->self);
    if (self == nullptr) return;
    env->CallVoidMethod(self, gPostEvent, what, arg1, arg2, obj);
    if (env->ExceptionCheck()) env->ExceptionClear();
    env->DeleteLocalRef(self);
}

Bytes outputFormat(Codec* c) {
    int32_t n = andruna_codec_format(c->h, 0, nullptr, 0);
    Bytes f(size_t(std::max(0, n)));
    if (n > 0) andruna_codec_format(c->h, 0, f.data(), uint32_t(f.size()));
    if (c->surface) {
        // As Android reports a decoder drawing to a Surface.
        Bytes g;
        for (const Entry& e : parseFormat(f.data(), f.size())) {
            if (e.key == "color-format") continue;
            g.push_back(e.type);
            g.push_back(uint8_t(e.key.size()));
            g.push_back(uint8_t(e.key.size() >> 8));
            g.insert(g.end(), e.key.begin(), e.key.end());
            for (int i = 0; i < 4; ++i) g.push_back(uint8_t(e.value.size() >> (8 * i)));
            g.insert(g.end(), e.value.begin(), e.value.end());
        }
        putInt(g, "color-format", COLOR_FormatSurface);
        return g;
    }
    return f;
}

size_t outputCapacityFor(const Bytes& f, bool video) {
    if (!video) return 256 * 1024;
    int64_t w = formatInt(f, "stride", formatInt(f, "width", 0));
    int64_t h = formatInt(f, "slice-height", formatInt(f, "height", 0));
    // Room for the decoder's alignment (16 to 64 pixels).
    w = (std::max<int64_t>(w, 16) + 63) & ~int64_t(63);
    h = (std::max<int64_t>(h, 16) + 31) & ~int64_t(31);
    return size_t(w * h * 3 / 2);
}

void allocate(Codec* c) {
    c->in.assign(kInputSlots, Slot{});
    for (Slot& s : c->in) s.mem.resize(c->inCapacity);
    c->out.assign(kOutputSlots, Slot{});
    for (Slot& s : c->out) s.mem.resize(c->outCapacity);
}

// An input slot the app may fill, or -1.
int takeInput(Codec* c) {
    if (c->input) return -1;  // its Surface is the input
    uint32_t pending = 0;
    andruna_codec_status(c->h, &pending, nullptr);
    if (pending >= kMaxPending) return -1;
    for (size_t i = 0; i < c->in.size(); ++i) {
        if (!c->in[i].client) {
            c->in[i].client = true;
            return int(i);
        }
    }
    return -1;
}

enum class Got { None, Buffer, Format, BuffersChanged, Error };

// Takes the next output into a free slot.
Got takeOutput(Codec* c, int64_t timeoutUs, int& index, int& err) {
    int slot = -1;
    for (size_t i = 0; i < c->out.size(); ++i) {
        if (!c->out[i].client) {
            slot = int(i);
            break;
        }
    }
    if (slot < 0) return Got::None;
    Slot& s = c->out[size_t(slot)];
    andruna_codec_buffer b{};
    b.size = sizeof(b);
    int32_t r = andruna_codec_dequeue(c->h, s.mem.data(), uint32_t(s.mem.size()), timeoutUs, &b);
    if (r == -ENOSPC) {
        // A larger frame than the slots hold: all output slots grow.
        c->outCapacity = std::max<size_t>(c->outCapacity, b.bytes);
        for (Slot& o : c->out) {
            if (!o.client) o.mem.resize(c->outCapacity);
        }
        if (c->buffersExposed && !c->async) return Got::BuffersChanged;
        r = andruna_codec_dequeue(c->h, s.mem.data(), uint32_t(s.mem.size()), 0, &b);
    }
    if (r == ANDRUNA_CODEC_FORMAT_CHANGED) {
        c->outFormat = outputFormat(c);
        if (c->surface) c->surface->setFormat(c->outFormat);
        size_t want = c->encoder ? 0 : outputCapacityFor(c->outFormat, c->video);
        if (want > c->outCapacity) {
            c->outCapacity = want;
            for (Slot& o : c->out) {
                if (!o.client) o.mem.resize(want);
            }
            if (c->buffersExposed && !c->async) c->buffersChanged = true;
        }
        return Got::Format;
    }
    if (r == ANDRUNA_CODEC_BUFFER) {
        s.client = true;
        s.size = b.bytes;
        s.flags = b.flags;
        s.timeUs = b.time_us;
        index = slot;
        return Got::Buffer;
    }
    if (r < 0) {
        err = r;
        return Got::Error;
    }
    return Got::None;
}

jobject bufferInfo(JNIEnv* env, const Slot& s) {
    jobject info = env->NewObject(gBufferInfoClass, gBufferInfoCtor);
    if (info) env->CallVoidMethod(info, gBufferInfoSet, 0, jint(s.size), jlong(s.timeUs), jint(s.flags));
    return info;
}

// Callback mode: offers input slots and delivers outputs on a thread of
// its own, through MediaCodec's event handler as Android's codec does.
void pumpMain(Codec* c) {
    ScopedAttach attach("MediaCodec");
    JNIEnv* env = attach.env();
    if (!env) return;
    std::unique_lock<std::mutex> g(c->mu);
    while (!c->pumpQuit) {
        if (!c->started || c->paused || c->errorPosted) {
            c->cv.wait(g);
            continue;
        }
        bool progress = false;
        int i;
        while ((i = takeInput(c)) >= 0) {
            g.unlock();
            post(env, c, EVENT_CALLBACK, CB_INPUT_AVAILABLE, i, nullptr);
            g.lock();
            progress = true;
        }
        if (c->pumpQuit || !c->started || c->paused) continue;
        int index = -1, err = 0;
        Got got = takeOutput(c, 0, index, err);
        if (got == Got::Format) {
            jobject map = formatToMap(env, c->outFormat);
            g.unlock();
            post(env, c, EVENT_CALLBACK, CB_OUTPUT_FORMAT_CHANGED, 0, map);
            if (map) env->DeleteLocalRef(map);
            g.lock();
            progress = true;
        } else if (got == Got::Buffer) {
            jobject info = bufferInfo(env, c->out[size_t(index)]);
            g.unlock();
            post(env, c, EVENT_CALLBACK, CB_OUTPUT_AVAILABLE, index, info);
            if (info) env->DeleteLocalRef(info);
            g.lock();
            progress = true;
        } else if (got == Got::Error) {
            c->errorPosted = true;
            jobject e = env->NewObject(gCodecExceptionClass, gCodecExceptionCtor, jint(err),
                                       ACTION_CODE_FATAL, env->NewStringUTF("codec error"));
            g.unlock();
            post(env, c, EVENT_CALLBACK, CB_ERROR, 0, e);
            if (e) env->DeleteLocalRef(e);
            g.lock();
        }
        if (!progress) c->cv.wait_for(g, std::chrono::milliseconds(2));
    }
}

// With `control` held.
void stopPump(Codec* c, std::unique_lock<std::mutex>& g) {
    if (!c->pump.joinable()) return;
    c->pumpQuit = true;
    c->cv.notify_all();
    g.unlock();
    c->pump.join();
    g.lock();
    c->pumpQuit = false;
}

// Before the host's codec is closed: no picture goes to it after this.
void dropInput(Codec* c) {
    if (c->input) c->input->detach();
    c->input.reset();
}

void closeCodec(Codec* c, std::unique_lock<std::mutex>& g) {
    stopPump(c, g);
    dropInput(c);
    if (c->h) andruna_codec_close(c->h);
    c->h = 0;
    c->surface.reset();
    c->in.clear();
    c->out.clear();
}

// ---------------------------------------------------------------------
// MediaCodec

void init(JNIEnv*, jclass) {}

void setup(JNIEnv* env, jobject thiz, jstring name, jboolean nameIsType, jboolean encoder, jint,
           jint) {
    if (name == nullptr) {
        throwIt(env, "java/lang/NullPointerException", "No codec name specified");
        return;
    }
    const char* s = env->GetStringUTFChars(name, nullptr);
    std::string n = s ? s : "";
    env->ReleaseStringUTFChars(name, s);
    if (!andruna_codec_available()) {
        throwIt(env, "java/io/IOException", "Failed to find matching codec: no media codecs");
        return;
    }
    uint32_t flags = (nameIsType ? 0 : ANDRUNA_CODEC_BY_NAME) | (encoder ? ANDRUNA_CODEC_ENCODER : 0);
    uint64_t h = 0;
    int32_t r = andruna_codec_create(n.c_str(), flags, &h);
    if (r == -ENOENT) {
        // As Android's MediaCodec::CreateByType/CreateByComponentName.
        std::string msg = "Failed to initialize " + n + ", error 0xfffffffe (NAME_NOT_FOUND)";
        throwIt(env, "java/lang/IllegalArgumentException", msg.c_str());
        return;
    }
    if (r != 0) {
        std::string msg = "Failed to find matching codec " + n + ", error " + std::to_string(r);
        throwIt(env, "java/io/IOException", msg.c_str());
        return;
    }
    auto c = std::make_shared<Codec>();
    c->h = h;
    c->self = env->NewWeakGlobalRef(thiz);
    char cname[64] = {};
    andruna_codec_name(h, cname, sizeof cname);
    c->name = cname;
    c->encoder = c->name.size() > 8 && c->name.compare(c->name.size() - 8, 8, ".encoder") == 0;
    c->video = n.rfind("video/", 0) == 0 || c->name.find(".avc.") != std::string::npos ||
               c->name.find(".hevc.") != std::string::npos ||
               c->name.find(".vp") != std::string::npos ||
               c->name.find(".av1.") != std::string::npos ||
               c->name.find(".mpeg4.") != std::string::npos ||
               c->name.find(".h263.") != std::string::npos ||
               c->name.find(".mpeg2.") != std::string::npos;
    andruna::setHeld(env, thiz, gContext, std::move(c));
}

void release(JNIEnv* env, jobject thiz) {
    const auto c = andruna::takeHeld<Codec>(env, thiz, gContext);
    if (!c) return;
    std::lock_guard<std::mutex> control(c->control);
    std::unique_lock<std::mutex> g(c->mu);
    c->released = true;
    c->configured = c->started = false;
    closeCodec(c, g);
    env->DeleteWeakGlobalRef(c->self);
    c->self = nullptr;
}

// Back to the uninitialized state: a new instance of the same codec (the
// host's is configured once), which configure() may set up again.
void renew(Codec* c) {
    uint64_t h = 0;
    dropInput(c);
    if (c->h) andruna_codec_close(c->h);
    c->h = 0;
    if (!c->released &&
        andruna_codec_create(c->name.c_str(), ANDRUNA_CODEC_BY_NAME, &h) == 0) {
        c->h = h;
    }
    c->configured = c->started = c->paused = c->errorPosted = false;
    c->formatPending = c->buffersChanged = c->buffersExposed = false;
    c->surface.reset();
    c->in.clear();
    c->out.clear();
}

void reset(JNIEnv* env, jobject thiz) {
    const auto c = need(env, thiz);
    if (!c) return;
    std::lock_guard<std::mutex> control(c->control);
    std::unique_lock<std::mutex> g(c->mu);
    stopPump(c, g);
    renew(c);
    c->async = false;
}

void setCallback(JNIEnv* env, jobject thiz, jobject cb) {
    const auto c = need(env, thiz);
    if (!c) return;
    std::unique_lock<std::mutex> g(c->mu);
    if (c->started) {
        throwIt(env, "java/lang/IllegalStateException", "setCallback after start");
        return;
    }
    c->async = cb != nullptr;
}

void configure(JNIEnv* env, jobject thiz, jobjectArray keys, jobjectArray values, jobject surface,
               jobject crypto, jobject descrambler, jint flags) {
    const auto c = need(env, thiz);
    if (!c) return;
    std::lock_guard<std::mutex> control(c->control);
    std::unique_lock<std::mutex> g(c->mu);
    if (c->released) {
        throwIt(env, "java/lang/IllegalStateException", "released");
        return;
    }
    if (c->configured) {
        throwIt(env, "java/lang/IllegalStateException", "configured already");
        return;
    }
    if (crypto != nullptr || descrambler != nullptr) {
        throwIt(env, "java/lang/IllegalArgumentException", "secure decoding is not supported");
        return;
    }
    if (flags & CONFIGURE_FLAG_USE_BLOCK_MODEL) {
        throwIt(env, "java/lang/IllegalArgumentException", "the block model is not supported");
        return;
    }
    if (((flags & CONFIGURE_FLAG_ENCODE) != 0) != c->encoder) {
        throwIt(env, "java/lang/IllegalArgumentException",
                c->encoder ? "an encoder needs CONFIGURE_FLAG_ENCODE" : "not an encoder");
        return;
    }
    if (c->encoder && surface != nullptr) {
        throwIt(env, "java/lang/IllegalArgumentException", "an encoder has no output surface");
        return;
    }
    Bytes f;
    if (!arraysToFormat(env, keys, values, f)) {
        throwIt(env, "java/lang/IllegalArgumentException", nullptr);
        return;
    }
    int32_t r = andruna_codec_configure(c->h, f.data(), uint32_t(f.size()));
    if (r == -EINVAL) {
        throwIt(env, "java/lang/IllegalArgumentException", "the format is incomplete for this codec");
        return;
    }
    if (r != 0) {
        throwCodec(env, r, "the codec does not take this format");
        return;
    }
    if (surface != nullptr && c->video) {
        c->surface = VideoOut::fromSurface(env, surface);
    }
    c->outFormat = outputFormat(c);
    if (c->surface) c->surface->setFormat(c->outFormat);
    c->inCapacity = size_t(std::max<int64_t>(formatInt(f, "max-input-size", 0), 0));
    if (c->inCapacity == 0) {
        int64_t w = formatInt(f, "width", 0), h = formatInt(f, "height", 0);
        c->inCapacity = c->video ? size_t(std::max<int64_t>(w * h * 3 / 4, 1 << 20)) : 64 * 1024;
    }
    c->outCapacity = outputCapacityFor(c->outFormat, c->video);
    int32_t n = andruna_codec_format(c->h, 1, nullptr, 0);
    c->inFormat.assign(size_t(std::max(0, n)), 0);
    if (n > 0) andruna_codec_format(c->h, 1, c->inFormat.data(), uint32_t(c->inFormat.size()));
    if (c->encoder && c->video) {
        // Whole pictures in the layout of the input format.
        size_t picture = size_t(formatInt(c->inFormat, "stride", 0) *
                                formatInt(c->inFormat, "slice-height", 0) * 3 / 2);
        c->inCapacity = std::max(c->inCapacity, picture);
        c->outCapacity = std::max<size_t>(picture / 2, 256 * 1024);  // grows when a frame needs it
    } else if (c->encoder) {
        c->outCapacity = 16 * 1024;
    }
    c->configured = true;
}

void setSurface(JNIEnv* env, jobject thiz, jobject surface) {
    const auto c = need(env, thiz);
    if (!c) return;
    std::unique_lock<std::mutex> g(c->mu);
    if (!c->surface) {
        throwIt(env, "java/lang/IllegalArgumentException", "not configured with a surface");
        return;
    }
    c->surface = VideoOut::fromSurface(env, surface);
    if (c->surface) c->surface->setFormat(c->outFormat);
}

void detachSurface(JNIEnv* env, jobject thiz) {
    const auto c = need(env, thiz);
    if (!c) return;
    std::unique_lock<std::mutex> g(c->mu);
    c->surface.reset();
}

// Whether an input surface can be set now; throws when not.
bool wantsInput(JNIEnv* env, Codec* c) {
    if (c->configured && !c->started && c->encoder && c->video && !c->input &&
        formatInt(c->inFormat, "color-format", 0) == COLOR_FormatSurface) {
        return true;
    }
    throwIt(env, "java/lang/IllegalStateException",
            "an input surface needs a configured video encoder with COLOR_FormatSurface");
    return false;
}

void setInput(Codec* c, std::shared_ptr<InputSurface> s) {
    s->attach(c->h, InputSurface::layoutOf(c->inFormat));
    c->input = std::move(s);
}

jobject createInputSurface(JNIEnv* env, jobject thiz) {
    const auto c = need(env, thiz);
    if (!c) return nullptr;
    std::unique_lock<std::mutex> g(c->mu);
    if (!wantsInput(env, c)) return nullptr;
    std::shared_ptr<InputSurface> s = InputSurface::create(0, 0);
    if (!s) {
        throwCodec(env, -ENOSYS, "no input surface in this process");
        return nullptr;
    }
    jobject o = s->object(env);
    if (o != nullptr) setInput(c, std::move(s));
    return o;
}

void start(JNIEnv* env, jobject thiz) {
    const auto c = need(env, thiz);
    if (!c) return;
    std::lock_guard<std::mutex> control(c->control);
    std::unique_lock<std::mutex> g(c->mu);
    if (!c->configured) {
        throwIt(env, "java/lang/IllegalStateException", "not configured");
        return;
    }
    if (c->started) {
        // Callback mode: start() after flush() resumes.
        c->paused = false;
        c->cv.notify_all();
        return;
    }
    allocate(c);
    c->started = true;
    c->paused = false;
    if (c->input) c->input->run(true);
    if (c->async && !c->pump.joinable()) c->pump = std::thread(pumpMain, c.get());
    c->cv.notify_all();
}

void stop(JNIEnv* env, jobject thiz) {
    const auto c = need(env, thiz);
    if (!c) return;
    std::lock_guard<std::mutex> control(c->control);
    std::unique_lock<std::mutex> g(c->mu);
    stopPump(c, g);
    // The callback stays set, as on Android.
    renew(c);
}

void flush(JNIEnv* env, jobject thiz) {
    const auto c = need(env, thiz);
    if (!c) return;
    std::unique_lock<std::mutex> g(c->mu);
    if (!c->started) {
        throwIt(env, "java/lang/IllegalStateException", "not started");
        return;
    }
    andruna_codec_flush(c->h);
    for (Slot& s : c->in) s.client = false;
    for (Slot& s : c->out) s.client = false;
    if (c->async) c->paused = true;
}

void queueInput(JNIEnv* env, jobject thiz, jint index, jint offset, jint size, jlong timeUs,
                jint flags) {
    const auto c = need(env, thiz);
    if (!c) return;
    std::unique_lock<std::mutex> g(c->mu);
    if (!c->started || index < 0 || size_t(index) >= c->in.size() || !c->in[size_t(index)].client) {
        throwIt(env, "java/lang/IllegalStateException", "not a dequeued input buffer");
        return;
    }
    Slot& s = c->in[size_t(index)];
    if (offset < 0 || size < 0 || size_t(offset) + size_t(size) > s.mem.size()) {
        throwCodec(env, -EINVAL, "the buffer's range is outside it");
        return;
    }
    int32_t r = andruna_codec_queue(c->h, s.mem.data() + offset, uint32_t(size), timeUs, uint32_t(flags));
    s.client = false;
    c->cv.notify_all();
    if (r < 0) throwCodec(env, r, "the codec failed");
}

void queueInputs(JNIEnv* env, jobject thiz, jint index, jobjectArray infos) {
    const auto c = need(env, thiz);
    if (!c) return;
    std::unique_lock<std::mutex> g(c->mu);
    if (!c->started || index < 0 || size_t(index) >= c->in.size() || !c->in[size_t(index)].client ||
        infos == nullptr) {
        throwIt(env, "java/lang/IllegalStateException", "not a dequeued input buffer");
        return;
    }
    Slot& s = c->in[size_t(index)];
    jfieldID fOffset = env->GetFieldID(gBufferInfoClass, "offset", "I");
    jfieldID fSize = env->GetFieldID(gBufferInfoClass, "size", "I");
    jfieldID fTime = env->GetFieldID(gBufferInfoClass, "presentationTimeUs", "J");
    jfieldID fFlags = env->GetFieldID(gBufferInfoClass, "flags", "I");
    jsize n = env->GetArrayLength(infos);
    for (jsize i = 0; i < n; ++i) {
        jobject info = env->GetObjectArrayElement(infos, i);
        if (!info) continue;
        jint off = env->GetIntField(info, fOffset), size = env->GetIntField(info, fSize);
        if (off >= 0 && size >= 0 && size_t(off) + size_t(size) <= s.mem.size()) {
            andruna_codec_queue(c->h, s.mem.data() + off, uint32_t(size), env->GetLongField(info, fTime),
                                uint32_t(env->GetIntField(info, fFlags)));
        }
        env->DeleteLocalRef(info);
    }
    s.client = false;
    c->cv.notify_all();
}

void queueSecure(JNIEnv* env, jobject, jint, jint, jobject, jlong, jint) {
    throwIt(env, "java/lang/IllegalStateException", "secure decoding is not supported");
}

void queueSecures(JNIEnv* env, jobject, jint, jobjectArray, jobjectArray) {
    throwIt(env, "java/lang/IllegalStateException", "secure decoding is not supported");
}

int64_t nowUs() {
    timespec t{};
    clock_gettime(CLOCK_MONOTONIC, &t);
    return int64_t(t.tv_sec) * 1000000 + t.tv_nsec / 1000;
}

jint dequeueInput(JNIEnv* env, jobject thiz, jlong timeoutUs) {
    const auto c = need(env, thiz);
    if (!c) return INFO_TRY_AGAIN_LATER;
    std::unique_lock<std::mutex> g(c->mu);
    if (!c->started || c->async) {
        throwIt(env, "java/lang/IllegalStateException", nullptr);
        return INFO_TRY_AGAIN_LATER;
    }
    int64_t end = timeoutUs < 0 ? INT64_MAX : nowUs() + timeoutUs;
    while (true) {
        int i = takeInput(c);
        if (i >= 0) return i;
        if (nowUs() >= end) return INFO_TRY_AGAIN_LATER;
        c->cv.wait_for(g, std::chrono::milliseconds(2));
        if (!c->started || c->released) return INFO_TRY_AGAIN_LATER;
    }
}

jint dequeueOutput(JNIEnv* env, jobject thiz, jobject info, jlong timeoutUs) {
    const auto c = need(env, thiz);
    if (!c) return INFO_TRY_AGAIN_LATER;
    std::unique_lock<std::mutex> g(c->mu);
    if (!c->started || c->async) {
        throwIt(env, "java/lang/IllegalStateException", nullptr);
        return INFO_TRY_AGAIN_LATER;
    }
    if (c->buffersChanged) {
        c->buffersChanged = false;
        return INFO_OUTPUT_BUFFERS_CHANGED;
    }
    int index = -1, err = 0;
    // Waits outside the lock would let queueInput in; the host waits up
    // to the time-out itself, in steps so input can be queued meanwhile.
    int64_t end = timeoutUs < 0 ? INT64_MAX : nowUs() + timeoutUs;
    while (true) {
        Got got = takeOutput(c, 0, index, err);
        switch (got) {
            case Got::Format: return INFO_OUTPUT_FORMAT_CHANGED;
            case Got::BuffersChanged: return INFO_OUTPUT_BUFFERS_CHANGED;
            case Got::Error: throwCodec(env, err, "codec error"); return INFO_TRY_AGAIN_LATER;
            case Got::Buffer: {
                const Slot& s = c->out[size_t(index)];
                env->CallVoidMethod(info, gBufferInfoSet, 0, jint(s.size), jlong(s.timeUs), jint(s.flags));
                return index;
            }
            case Got::None: break;
        }
        if (nowUs() >= end) return INFO_TRY_AGAIN_LATER;
        c->cv.wait_for(g, std::chrono::milliseconds(1));
        if (!c->started || c->released) return INFO_TRY_AGAIN_LATER;
    }
}

void releaseOutput(JNIEnv* env, jobject thiz, jint index, jboolean render, jboolean, jlong) {
    const auto c = need(env, thiz);
    if (!c) return;
    std::unique_lock<std::mutex> g(c->mu);
    if (index < 0 || size_t(index) >= c->out.size() || !c->out[size_t(index)].client) {
        throwIt(env, "java/lang/IllegalStateException", "not a dequeued output buffer");
        return;
    }
    Slot& s = c->out[size_t(index)];
    // Rendered at once (quality debt: no scheduling at the time given).
    if (render && c->surface && s.size > 0) c->surface->render(s.mem.data(), s.size, s.timeUs * 1000);
    s.client = false;
    if (s.mem.size() < c->outCapacity) s.mem.resize(c->outCapacity);
    c->cv.notify_all();
}

void signalEndOfInput(JNIEnv* env, jobject thiz) {
    const auto c = need(env, thiz);
    if (!c) return;
    std::unique_lock<std::mutex> g(c->mu);
    if (!c->started || !c->input || !c->input->endOfStream()) {
        throwIt(env, "java/lang/IllegalStateException", "no input surface");
    }
}

jobject formatNative(JNIEnv* env, jobject thiz, jboolean input) {
    const auto c = need(env, thiz);
    if (!c) return nullptr;
    std::unique_lock<std::mutex> g(c->mu);
    if (!c->configured) {
        throwIt(env, "java/lang/IllegalStateException", nullptr);
        return nullptr;
    }
    if (input) {
        return formatToMap(env, c->inFormat);
    }
    return formatToMap(env, c->outFormat);
}

jobject outputFormatOf(JNIEnv* env, jobject thiz, jint index) {
    const auto c = need(env, thiz);
    if (!c) return nullptr;
    std::unique_lock<std::mutex> g(c->mu);
    if (index < 0 || size_t(index) >= c->out.size() || !c->out[size_t(index)].client) {
        throwIt(env, "java/lang/IllegalStateException", nullptr);
        return nullptr;
    }
    return formatToMap(env, c->outFormat);
}

jobjectArray buffers(JNIEnv* env, jobject thiz, jboolean input) {
    const auto c = need(env, thiz);
    if (!c) return nullptr;
    std::unique_lock<std::mutex> g(c->mu);
    if (!c->started || c->async) {
        // As Android: no buffer arrays in callback mode.
        throwIt(env, "java/lang/IllegalStateException", nullptr);
        return nullptr;
    }
    std::vector<Slot>& slots = input ? c->in : c->out;
    jclass bb = env->FindClass("java/nio/ByteBuffer");
    jobjectArray a = env->NewObjectArray(jsize(slots.size()), bb, nullptr);
    if (!a) return nullptr;
    if (!input && c->surface) return a;  // null entries, as with a Surface
    for (size_t i = 0; i < slots.size(); ++i) {
        jobject b = directBuffer(env, slots[i].mem.data(), int64_t(slots[i].mem.size()));
        env->SetObjectArrayElement(a, jsize(i), b);
        if (b) env->DeleteLocalRef(b);
    }
    c->buffersExposed = true;
    return a;
}

jobject buffer(JNIEnv* env, jobject thiz, jboolean input, jint index) {
    const auto c = need(env, thiz);
    if (!c) return nullptr;
    std::unique_lock<std::mutex> g(c->mu);
    std::vector<Slot>& slots = input ? c->in : c->out;
    if (index < 0 || size_t(index) >= slots.size() || !slots[size_t(index)].client) return nullptr;
    if (!input && c->surface) return nullptr;
    Slot& s = slots[size_t(index)];
    jobject b = directBuffer(env, s.mem.data(), int64_t(s.mem.size()));
    if (b && !input) {
        jobject r = env->CallObjectMethod(b, gBufferLimit, jint(s.size));
        if (r) env->DeleteLocalRef(r);
    }
    return b;
}

// A dequeued raw video buffer as an Image (YUV_420_888) over its memory:
// an encoder's input, or a decoder's output without a Surface.
jobject image(JNIEnv* env, jobject thiz, jboolean input, jint index) {
    const auto c = need(env, thiz);
    if (!c) return nullptr;
    std::unique_lock<std::mutex> g(c->mu);
    std::vector<Slot>& slots = input ? c->in : c->out;
    if (!c->video || bool(input) != c->encoder || c->surface || index < 0 ||
        size_t(index) >= slots.size() || !slots[size_t(index)].client) {
        return nullptr;
    }
    Slot& s = slots[size_t(index)];
    const Bytes& f = input ? c->inFormat : c->outFormat;
    const int32_t left = int32_t(formatInt(f, "crop-left", 0));
    const int32_t top = int32_t(formatInt(f, "crop-top", 0));
    const int32_t w = int32_t(formatInt(f, "width", 0)), h = int32_t(formatInt(f, "height", 0));
    const int32_t stride = int32_t(formatInt(f, "stride", w));
    const int32_t slice = int32_t(formatInt(f, "slice-height", h));
    const int64_t color = formatInt(f, "color-format", 0);
    const bool planar = color == COLOR_FormatYUV420Planar || color == COLOR_FormatYUV420PackedPlanar;
    const int64_t luma = int64_t(stride) * slice;
    const int64_t bytes = input ? int64_t(s.mem.size()) : int64_t(s.size);
    // Within the buffer, whatever the format says.
    if (w < 1 || h < 1 || left < 0 || top < 0 || left + w > stride || top + h > slice ||
        luma + luma / 2 > bytes) {
        return nullptr;
    }
    const int32_t u = int32_t(luma);
    // MediaImage2: type YUV, 3 planes, the size, 8 bits in 8, then each
    // plane's offset, column and row increments and subsampling.
    const int32_t info[26] = {
            1, 3, w, h, 8, 8,
            0, 1, stride, 1, 1,
            u, planar ? 1 : 2, planar ? stride / 2 : stride, 2, 2,
            planar ? u + stride / 2 * (slice / 2) : u + 1, planar ? 1 : 2,
            planar ? stride / 2 : stride, 2, 2,
    };
    static_assert(sizeof(info) == 104, "MediaImage2");
    jclass cls = env->FindClass("android/media/MediaCodec$MediaImage");
    jmethodID ctor = cls ? env->GetMethodID(cls, "<init>",
                                            "(Ljava/nio/ByteBuffer;Ljava/nio/ByteBuffer;ZJII"
                                            "Landroid/graphics/Rect;)V")
                         : nullptr;
    jclass bb = env->FindClass("java/nio/ByteBuffer");
    if (!ctor || !bb) return nullptr;  // the exception says what is missing
    // The Image keeps its description: a buffer of its own.
    jmethodID allocate = env->GetStaticMethodID(bb, "allocateDirect", "(I)Ljava/nio/ByteBuffer;");
    jobject desc = env->CallStaticObjectMethod(bb, allocate, jint(sizeof(info)));
    if (!desc) return nullptr;
    memcpy(env->GetDirectBufferAddress(desc), info, sizeof(info));
    jclass orderCls = env->FindClass("java/nio/ByteOrder");
    jobject order = env->CallStaticObjectMethod(
            orderCls, env->GetStaticMethodID(orderCls, "nativeOrder", "()Ljava/nio/ByteOrder;"));
    env->CallObjectMethod(
            desc, env->GetMethodID(bb, "order", "(Ljava/nio/ByteOrder;)Ljava/nio/ByteBuffer;"),
            order);
    jobject data = directBuffer(env, s.mem.data(), bytes);
    if (!data || env->ExceptionCheck()) return nullptr;
    return env->NewObject(cls, ctor, data, desc, jboolean(!input),
                          jlong(input ? 0 : s.timeUs * 1000), jint(left),
                          jint(top), nullptr);
}

jstring canonicalName(JNIEnv* env, jobject thiz) {
    const auto c = need(env, thiz);
    return c ? env->NewStringUTF(c->name.c_str()) : nullptr;
}

jobject ownCodecInfo(JNIEnv*, jobject) { return nullptr; }

jobject metrics(JNIEnv* env, jobject) {
    jclass c = env->FindClass("android/os/PersistableBundle");
    return c ? env->NewObject(c, env->GetMethodID(c, "<init>", "()V")) : nullptr;
}

jobject emptyList(JNIEnv* env) {
    jclass c = env->FindClass("java/util/ArrayList");
    return env->NewObject(c, env->GetMethodID(c, "<init>", "()V"));
}
jobject emptyListOf(JNIEnv* env, jobject) { return emptyList(env); }
jobject emptyListStatic(JNIEnv* env, jclass) { return emptyList(env); }

void setParameters(JNIEnv* env, jobject thiz, jobjectArray keys, jobjectArray values) {
    const auto c = need(env, thiz);
    if (!c) return;
    std::unique_lock<std::mutex> g(c->mu);
    Bytes f;
    if (!c->started || !andruna_codec_parameters || !arraysToFormat(env, keys, values, f)) return;
    if (c->input) {
        const int64_t drop = formatInt(f, "drop-input-frames", -1);
        if (drop >= 0) c->input->suspend(drop != 0);
        const int64_t offset = formatInt(f, "time-offset-us", INT64_MIN);
        if (offset != INT64_MIN) c->input->offset(offset);
    }
    andruna_codec_parameters(c->h, f.data(), uint32_t(f.size()));
}
void ignoreInt(JNIEnv*, jobject, jint) {}
void ignoreInts(JNIEnv*, jobject, jint, jint) {}
void ignoreBool(JNIEnv*, jobject, jboolean) {}
void ignoreList(JNIEnv*, jobject, jobject) {}
jobject parameterDescriptor(JNIEnv*, jobject, jstring) { return nullptr; }
void unsupported(JNIEnv* env) { throwIt(env, "java/lang/IllegalStateException", "not supported"); }

// MediaCodec$PersistentSurface: a Surface whose mPersistentObject is a
// std::shared_ptr<InputSurface>*.
jfieldID persistentField(JNIEnv* env) {
    static const jfieldID f = env->GetFieldID(
            env->FindClass("android/media/MediaCodec$PersistentSurface"), "mPersistentObject", "J");
    return f;
}

jobject persistentSurface(JNIEnv* env, jclass) {
    std::shared_ptr<InputSurface> s = InputSurface::create(0, 0);
    if (!s) {
        unsupported(env);
        return nullptr;
    }
    jclass cls = env->FindClass("android/media/MediaCodec$PersistentSurface");
    jclass surface = env->FindClass("android/view/Surface");
    jobject o = env->NewObject(cls, env->GetMethodID(cls, "<init>", "()V"));
    if (o == nullptr) return nullptr;
    jobject lock = env->GetObjectField(o, env->GetFieldID(surface, "mLock", "Ljava/lang/Object;"));
    if (lock == nullptr || env->MonitorEnter(lock) != JNI_OK) return nullptr;
    env->CallVoidMethod(o, env->GetMethodID(surface, "setNativeObjectLocked", "(J)V"),
                        static_cast<jlong>(reinterpret_cast<intptr_t>(s->window())));
    env->MonitorExit(lock);
    env->SetLongField(o, persistentField(env),
                      static_cast<jlong>(reinterpret_cast<intptr_t>(
                              new std::shared_ptr<InputSurface>(std::move(s)))));
    return o;
}

std::shared_ptr<InputSurface>* persistentOf(JNIEnv* env, jobject surface) {
    return surface == nullptr ? nullptr
                              : reinterpret_cast<std::shared_ptr<InputSurface>*>(
                                        static_cast<intptr_t>(env->GetLongField(
                                                surface, persistentField(env))));
}

void releasePersistent(JNIEnv* env, jclass, jobject surface) {
    // A codec that uses it keeps it until it stops.
    std::shared_ptr<InputSurface>* s = persistentOf(env, surface);
    if (s == nullptr) return;
    env->SetLongField(surface, persistentField(env), 0);
    delete s;
}

void setInputSurface(JNIEnv* env, jobject thiz, jobject surface) {
    const auto c = need(env, thiz);
    if (!c) return;
    std::unique_lock<std::mutex> g(c->mu);
    if (!wantsInput(env, c)) return;
    std::shared_ptr<InputSurface>* s = persistentOf(env, surface);
    if (s == nullptr) {
        throwIt(env, "java/lang/IllegalArgumentException", "the surface was released");
        return;
    }
    setInput(c, *s);
}
jobject mapHardwareBuffer(JNIEnv*, jclass, jobject) { return nullptr; }
void closeImage(JNIEnv*, jclass, jlong) {}
void queueLinearBlock(JNIEnv* env, jobject, jint, jobject, jobjectArray, jobjectArray, jobject,
                      jobject) {
    unsupported(env);
}
void queueHardwareBuffer(JNIEnv* env, jobject, jint, jobject, jlong, jint, jobject, jobject) {
    unsupported(env);
}
void outputFrame(JNIEnv* env, jobject, jobject, jint) { unsupported(env); }

#define M(name, sig, fn) {name, sig, reinterpret_cast<void*>(fn)}
const JNINativeMethod kCodecMethods[] = {
        M("native_release", "()V", release),
        M("native_reset", "()V", reset),
        M("native_releasePersistentInputSurface", "(Landroid/view/Surface;)V", releasePersistent),
        M("native_createPersistentInputSurface", "()Landroid/media/MediaCodec$PersistentSurface;",
          persistentSurface),
        M("native_setInputSurface", "(Landroid/view/Surface;)V", setInputSurface),
        M("native_enableOnFirstTunnelFrameReadyListener", "(Z)V", ignoreBool),
        M("native_enableOnFrameRenderedListener", "(Z)V", ignoreBool),
        M("native_setCallback", "(Landroid/media/MediaCodec$Callback;)V", setCallback),
        M("native_configure",
          "([Ljava/lang/String;[Ljava/lang/Object;Landroid/view/Surface;"
          "Landroid/media/MediaCrypto;Landroid/os/IHwBinder;I)V",
          configure),
        M("native_setSurface", "(Landroid/view/Surface;)V", setSurface),
        M("native_detachOutputSurface", "()V", detachSurface),
        M("createInputSurface", "()Landroid/view/Surface;", createInputSurface),
        M("native_start", "()V", start),
        M("native_stop", "()V", stop),
        M("native_flush", "()V", flush),
        M("native_queueInputBuffer", "(IIIJI)V", queueInput),
        M("native_queueInputBuffers", "(I[Ljava/lang/Object;)V", queueInputs),
        M("native_queueSecureInputBuffer", "(IILandroid/media/MediaCodec$CryptoInfo;JI)V", queueSecure),
        M("native_queueSecureInputBuffers", "(I[Ljava/lang/Object;[Ljava/lang/Object;)V", queueSecures),
        M("native_mapHardwareBuffer", "(Landroid/hardware/HardwareBuffer;)Landroid/media/Image;",
          mapHardwareBuffer),
        M("native_closeMediaImage", "(J)V", closeImage),
        M("native_queueLinearBlock",
          "(ILandroid/media/MediaCodec$LinearBlock;[Ljava/lang/Object;"
          "[Ljava/lang/Object;Ljava/util/ArrayList;Ljava/util/ArrayList;)V",
          queueLinearBlock),
        M("native_queueHardwareBuffer",
          "(ILandroid/hardware/HardwareBuffer;JILjava/util/ArrayList;Ljava/util/ArrayList;)V",
          queueHardwareBuffer),
        M("native_getOutputFrame", "(Landroid/media/MediaCodec$OutputFrame;I)V", outputFrame),
        M("native_dequeueInputBuffer", "(J)I", dequeueInput),
        M("native_dequeueOutputBuffer", "(Landroid/media/MediaCodec$BufferInfo;J)I", dequeueOutput),
        M("releaseOutputBuffer", "(IZZJ)V", releaseOutput),
        M("signalEndOfInputStream", "()V", signalEndOfInput),
        M("getFormatNative", "(Z)Ljava/util/Map;", formatNative),
        M("getOutputFormatNative", "(I)Ljava/util/Map;", outputFormatOf),
        M("getBuffers", "(Z)[Ljava/nio/ByteBuffer;", buffers),
        M("getBuffer", "(ZI)Ljava/nio/ByteBuffer;", buffer),
        M("getImage", "(ZI)Landroid/media/Image;", image),
        M("getCanonicalName", "()Ljava/lang/String;", canonicalName),
        M("getOwnCodecInfo", "()Landroid/media/MediaCodecInfo;", ownCodecInfo),
        M("native_getMetrics", "()Landroid/os/PersistableBundle;", metrics),
        M("setParameters", "([Ljava/lang/String;[Ljava/lang/Object;)V", setParameters),
        M("setVideoScalingMode", "(I)V", ignoreInt),
        M("native_setAudioPresentation", "(II)V", ignoreInts),
        M("native_getSupportedVendorParameters", "()Ljava/util/List;", emptyListOf),
        M("native_getParameterDescriptor",
          "(Ljava/lang/String;)Landroid/media/MediaCodec$ParameterDescriptor;", parameterDescriptor),
        M("native_subscribeToVendorParameters", "(Ljava/util/List;)V", ignoreList),
        M("native_unsubscribeFromVendorParameters", "(Ljava/util/List;)V", ignoreList),
        M("native_init", "()V", init),
        M("native_setup", "(Ljava/lang/String;ZZII)V", setup),
        M("native_finalize", "()V", release),
        M("native_getGloballyAvailableResources", "()Ljava/util/List;", emptyListStatic),
        M("native_getRequiredResources", "()Ljava/util/List;", emptyListOf),
};

// ---------------------------------------------------------------------
// MediaCodecList

bool infoAt(JNIEnv* env, jint index, struct andruna_codec_info& out) {
    out = {};
    out.size = sizeof(out);
    if (!andruna_codec_info || andruna_codec_info(index, &out) != 0) {
        throwIt(env, "java/lang/IllegalArgumentException", nullptr);
        return false;
    }
    return true;
}

jint listCount(JNIEnv*, jclass) { return andruna_codec_count ? andruna_codec_count() : 0; }

jstring listName(JNIEnv* env, jclass, jint index) {
    struct andruna_codec_info i;
    return infoAt(env, index, i) ? env->NewStringUTF(i.name) : nullptr;
}

jint listSecurity(JNIEnv*, jclass, jint) { return 0; }  // SECURITY_MODEL_SANDBOXED

jint listAttributes(JNIEnv* env, jclass, jint index) {
    struct andruna_codec_info i;
    return infoAt(env, index, i) ? jint(i.flags) : 0;
}

jobjectArray listTypes(JNIEnv* env, jclass, jint index) {
    struct andruna_codec_info i;
    if (!infoAt(env, index, i)) return nullptr;
    jobjectArray a = env->NewObjectArray(1, env->FindClass("java/lang/String"), nullptr);
    jstring s = env->NewStringUTF(i.mime);
    env->SetObjectArrayElement(a, 0, s);
    env->DeleteLocalRef(s);
    return a;
}

jobject listCapabilities(JNIEnv* env, jclass, jint index, jstring type) {
    struct andruna_codec_info i;
    if (type == nullptr || !infoAt(env, index, i)) {
        throwIt(env, "java/lang/IllegalArgumentException", nullptr);
        return nullptr;
    }
    const char* t = env->GetStringUTFChars(type, nullptr);
    bool match = t && strcasecmp(t, i.mime) == 0;
    env->ReleaseStringUTFChars(type, t);
    if (!match) {
        throwIt(env, "java/lang/IllegalArgumentException", nullptr);
        return nullptr;
    }
    jclass plCls = env->FindClass("android/media/MediaCodecInfo$CodecProfileLevel");
    jfieldID fProfile = env->GetFieldID(plCls, "profile", "I");
    jfieldID fLevel = env->GetFieldID(plCls, "level", "I");
    jobjectArray pls = env->NewObjectArray(jsize(i.profile_count), plCls, nullptr);
    for (uint32_t k = 0; k < i.profile_count && k < 16; ++k) {
        jobject pl = env->AllocObject(plCls);
        env->SetIntField(pl, fProfile, i.profiles[k][0]);
        env->SetIntField(pl, fLevel, i.profiles[k][1]);
        env->SetObjectArrayElement(pls, jsize(k), pl);
        env->DeleteLocalRef(pl);
    }
    std::vector<jint> colors;
    if (i.video && (i.flags & 1)) {
        colors = {COLOR_FormatYUV420Flexible, COLOR_FormatYUV420SemiPlanar, COLOR_FormatYUV420Planar,
                  COLOR_FormatSurface};
    } else if (i.video) {
        colors = {COLOR_FormatYUV420Flexible, COLOR_FormatYUV420SemiPlanar, COLOR_FormatSurface};
    }
    jintArray colorArray = env->NewIntArray(jsize(colors.size()));
    if (!colors.empty()) env->SetIntArrayRegion(colorArray, 0, jsize(colors.size()), colors.data());
    Bytes def;
    putString(def, "mime", i.mime);
    int32_t n = andruna_codec_caps(index, nullptr, 0);
    Bytes caps(size_t(std::max(0, n)));
    if (n > 0) andruna_codec_caps(index, caps.data(), uint32_t(caps.size()));
    jobject defMap = formatToMap(env, def);
    jobject capsMap = formatToMap(env, caps);
    jclass implCls = env->FindClass("android/media/MediaCodecInfo$CodecCapabilities$CodecCapsLegacyImpl");
    jclass capsCls = env->FindClass("android/media/MediaCodecInfo$CodecCapabilities");
    if (!implCls || !capsCls) {
        env->ExceptionClear();
        throwIt(env, "java/lang/IllegalStateException", "CodecCapabilities changed");
        return nullptr;
    }
    jmethodID implCtor = env->GetMethodID(implCls, "<init>",
                                          "([Landroid/media/MediaCodecInfo$CodecProfileLevel;[IZ"
                                          "Ljava/util/Map;Ljava/util/Map;)V");
    jmethodID capsCtor = env->GetMethodID(
            capsCls, "<init>", "(Landroid/media/MediaCodecInfo$CodecCapabilities$CodecCapsIntf;)V");
    if (!implCtor || !capsCtor) {
        env->ExceptionClear();
        throwIt(env, "java/lang/IllegalStateException", "CodecCapabilities changed");
        return nullptr;
    }
    jobject impl = env->NewObject(implCls, implCtor, pls, colorArray, JNI_FALSE, defMap, capsMap);
    if (!impl) return nullptr;
    return env->NewObject(capsCls, capsCtor, impl);
}

jobject globalSettings(JNIEnv* env, jclass) { return formatToMap(env, Bytes()); }

jint findByName(JNIEnv* env, jclass, jstring name) {
    if (name == nullptr) {
        throwIt(env, "java/lang/IllegalArgumentException", nullptr);
        return -ENOENT;
    }
    const char* s = env->GetStringUTFChars(name, nullptr);
    std::string n = s ? s : "";
    env->ReleaseStringUTFChars(name, s);
    jint count = listCount(env, nullptr);
    for (jint k = 0; k < count; ++k) {
        struct andruna_codec_info i{};
        i.size = sizeof(i);
        if (andruna_codec_info(k, &i) == 0 && n == i.name) return k;
    }
    return -ENOENT;
}

void listInit(JNIEnv*, jclass) {}

const JNINativeMethod kListMethods[] = {
        M("native_getCodecCount", "()I", listCount),
        M("getCanonicalName", "(I)Ljava/lang/String;", listName),
        M("getSecurityModel", "(I)I", listSecurity),
        M("getCodecName", "(I)Ljava/lang/String;", listName),
        M("getAttributes", "(I)I", listAttributes),
        M("getSupportedTypes", "(I)[Ljava/lang/String;", listTypes),
        M("getCodecCapabilities", "(ILjava/lang/String;)Landroid/media/MediaCodecInfo$CodecCapabilities;",
          listCapabilities),
        M("native_getGlobalSettings", "()Ljava/util/Map;", globalSettings),
        M("findCodecByName", "(Ljava/lang/String;)I", findByName),
        M("native_init", "()V", listInit),
};
#undef M

void registerEach(JNIEnv* env, jclass cls, const JNINativeMethod* m, size_t n) {
    for (size_t i = 0; i < n; ++i) {
        if (env->RegisterNatives(cls, &m[i], 1) < 0) {
            env->ExceptionClear();
            __android_log_print(ANDROID_LOG_WARN, kTag, "%s%s not registered", m[i].name, m[i].signature);
        }
    }
}

}  // namespace

std::shared_ptr<InputSurface> persistentInputSurface(JNIEnv* env, jobject surface) {
    std::shared_ptr<InputSurface>* s = persistentOf(env, surface);
    return s != nullptr ? *s : nullptr;
}

int registerMediaCodec(JNIEnv* env) {
    jclass cls = env->FindClass("android/media/MediaCodec");
    jclass info = env->FindClass("android/media/MediaCodec$BufferInfo");
    jclass ex = env->FindClass("android/media/MediaCodec$CodecException");
    jclass bb = env->FindClass("java/nio/ByteBuffer");
    if (!cls || !info || !ex || !bb) {
        env->ExceptionClear();
        return -1;
    }
    registerEach(env, cls, kCodecMethods, sizeof(kCodecMethods) / sizeof(kCodecMethods[0]));
    gContext = env->GetFieldID(cls, "mNativeContext", "J");
    gPostEvent = env->GetMethodID(cls, "postEventFromNative", "(IIILjava/lang/Object;)V");
    gBufferInfoClass = static_cast<jclass>(env->NewGlobalRef(info));
    gBufferInfoCtor = env->GetMethodID(info, "<init>", "()V");
    gBufferInfoSet = env->GetMethodID(info, "set", "(IIJI)V");
    gCodecExceptionClass = static_cast<jclass>(env->NewGlobalRef(ex));
    gCodecExceptionCtor = env->GetMethodID(ex, "<init>", "(IILjava/lang/String;)V");
    gBufferLimit = env->GetMethodID(bb, "limit", "(I)Ljava/nio/Buffer;");
    if (!gContext || !gPostEvent || !gBufferInfoCtor || !gBufferInfoSet || !gCodecExceptionCtor ||
        !gBufferLimit) {
        env->ExceptionClear();
        __android_log_print(ANDROID_LOG_ERROR, kTag, "MediaCodec's fields changed");
        return -1;
    }
    return 0;
}

int registerMediaCodecList(JNIEnv* env) {
    jclass cls = env->FindClass("android/media/MediaCodecList");
    if (!cls) {
        env->ExceptionClear();
        return -1;
    }
    registerEach(env, cls, kListMethods, sizeof(kListMethods) / sizeof(kListMethods[0]));
    return 0;
}

}  // namespace andruna_media
