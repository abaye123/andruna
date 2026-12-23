// Andruna: the NDK's AMediaCodec on the host's codecs (ADR 0198, ADR 0258).
//
// AOSP's NdkMediaCodec.cpp drives stagefright's MediaCodec. Here the host
// decodes and encodes (andruna_codec.h, ADR 0150): this file keeps the codec's states,
// its input and output buffers and the callback thread, with the return
// values of AOSP's functions. What the host cannot do fails as Android
// says: input surfaces and secure buffers are errors.

#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#include <android/log.h>
#include <android/native_window.h>
#include <media/NdkMediaCodec.h>

#include <algorithm>
#include <condition_variable>
#include <deque>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include "input_surface.h"
#include "mediandk_priv.h"

using namespace andruna_media;
using andruna_mediandk::fromMessage;
using andruna_mediandk::newFormat;
using andruna_mediandk::statusOf;

namespace {

constexpr const char* kTag = "NdkMediaCodec";

constexpr int kInputSlots = 8;
constexpr int kOutputSlots = 8;
// Inputs the host may hold undecoded before no input slot is offered.
constexpr uint32_t kMaxPending = 4;

constexpr int32_t kColorFormatSurface = 0x7F000789;

// MediaCodec's action codes.
constexpr int32_t kActionTransient = 1;
constexpr int32_t kActionRecoverable = 2;
constexpr int32_t kActionFatal = 0;

struct Slot {
    Bytes mem;
    bool client = false;  // dequeued by the app
    uint32_t size = 0;
    uint32_t flags = 0;
    int64_t timeUs = 0;
};

enum class Got { None, Buffer, Format, Error };

// The surfaces of AMediaCodec_createPersistentInputSurface by their window.
// They stay for the process's life: the NDK has no call that ends one but
// ANativeWindow_release, which this file does not see (quality debt).
std::mutex gPersistentMu;
std::map<ANativeWindow*, std::shared_ptr<InputSurface>> gPersistent;

int64_t monotonicNs() {
    timespec t{};
    clock_gettime(CLOCK_MONOTONIC, &t);
    return int64_t(t.tv_sec) * 1000000000 + t.tv_nsec;
}

int64_t nowUs() { return monotonicNs() / 1000; }

// What the host's list says of the codec of this name.
void lookUp(const std::string& name, bool& video, bool& encoder) {
    const int32_t n = andruna_codec_count ? andruna_codec_count() : 0;
    for (int32_t i = 0; i < n; ++i) {
        struct andruna_codec_info info{};
        info.size = sizeof(info);
        if (andruna_codec_info(i, &info) == 0 && name == info.name) {
            video = info.video != 0;
            encoder = (info.flags & 1) != 0;  // MediaCodecInfo's FLAG_IS_ENCODER
            return;
        }
    }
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

// The codec's state, shared with its callback thread, so that a codec
// deleted from its own callback ends cleanly.
struct State {
    std::mutex mu;
    std::condition_variable cv;
    AMediaCodec* codec = nullptr;  // null once deleted
    uint64_t h = 0;
    std::string name;
    bool video = false;
    bool encoder = false;
    bool configured = false;
    bool started = false;
    bool paused = false;  // flushed in callback mode: start() resumes
    bool quit = false;
    bool errorPosted = false;
    // Counts starts, stops and flushes: what a call or callback found
    // before one of them does not hold after it.
    uint32_t generation = 0;
    std::vector<Slot> in;
    std::vector<Slot> out;
    size_t inCapacity = 0;
    size_t outCapacity = 0;
    Bytes inFormat;
    Bytes outFormat;
    std::unique_ptr<VideoOut> surface;
    std::shared_ptr<InputSurface> input;  // in place of input buffers
    bool async = false;
    AMediaCodecOnAsyncNotifyCallback callback{};
    void* userdata = nullptr;
    AMediaCodecOnFrameRendered rendered = nullptr;
    void* renderedUserdata = nullptr;
    std::deque<std::pair<int64_t, int64_t>> renderedFrames;  // media us, system ns

    // No picture goes to the host's codec after this.
    void dropInput() {
        if (input) input->detach();
        input.reset();
    }

    // Whether an input surface can be set now.
    bool wantsInput() const {
        return configured && !started && encoder && video && !input &&
                formatInt(inFormat, "color-format", 0) == kColorFormatSurface;
    }

    ~State() {
        dropInput();
        if (h) andruna_codec_close(h);
    }

    Bytes format(int32_t input) {
        const int32_t n = andruna_codec_format(h, input, nullptr, 0);
        Bytes f(size_t(std::max(0, n)));
        if (n > 0) andruna_codec_format(h, input, f.data(), uint32_t(f.size()));
        return f;
    }

    void readOutputFormat() {
        outFormat = format(0);
        if (surface) {
            surface->setFormat(outFormat);
            // As Android reports a decoder drawing to a Surface: the later
            // entry of a key is the one a message keeps.
            putInt(outFormat, "color-format", kColorFormatSurface);
        }
    }

    void releaseSlots() {
        for (Slot& s : in) s.client = false;
        for (Slot& s : out) s.client = false;
        generation++;
    }

    // An input slot the app may fill, or -1.
    int takeInput() {
        if (input) return -1;  // its window is the input
        uint32_t pending = 0;
        andruna_codec_status(h, &pending, nullptr);
        if (pending >= kMaxPending) return -1;
        for (size_t i = 0; i < in.size(); ++i) {
            if (!in[i].client) {
                in[i].client = true;
                return int(i);
            }
        }
        return -1;
    }

    void growOutput(size_t capacity) {
        outCapacity = std::max(outCapacity, capacity);
        for (Slot& o : out) {
            if (!o.client && o.mem.size() < outCapacity) o.mem.resize(outCapacity);
        }
    }

    // Takes the next output into a free slot.
    Got takeOutput(int& index, int& err) {
        int slot = -1;
        for (size_t i = 0; i < out.size(); ++i) {
            if (!out[i].client) {
                slot = int(i);
                break;
            }
        }
        if (slot < 0) return Got::None;
        Slot& s = out[size_t(slot)];
        andruna_codec_buffer b{};
        b.size = sizeof(b);
        int32_t r = andruna_codec_dequeue(h, s.mem.data(), uint32_t(s.mem.size()), 0, &b);
        if (r == -ENOSPC) {
            growOutput(b.bytes);
            r = andruna_codec_dequeue(h, s.mem.data(), uint32_t(s.mem.size()), 0, &b);
        }
        if (r == ANDRUNA_CODEC_FORMAT_CHANGED) {
            readOutputFormat();
            if (!encoder) growOutput(outputCapacityFor(outFormat, video));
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
};

// Delivers the callbacks: frames drawn, and in callback mode the buffers,
// formats and errors, one at a time and without the codec's lock.
void callbackMain(std::shared_ptr<State> s) {
    std::unique_lock<std::mutex> g(s->mu);
    while (!s->quit) {
        if (!s->renderedFrames.empty()) {
            const auto frame = s->renderedFrames.front();
            s->renderedFrames.pop_front();
            const auto fn = s->rendered;
            void* user = s->renderedUserdata;
            AMediaCodec* codec = s->codec;
            if (fn != nullptr) {
                g.unlock();
                fn(codec, user, frame.first, frame.second);
                g.lock();
            }
            continue;
        }
        if (!s->async || !s->started || s->paused || s->errorPosted) {
            s->cv.wait(g);
            continue;
        }
        const AMediaCodecOnAsyncNotifyCallback cb = s->callback;
        void* user = s->userdata;
        AMediaCodec* codec = s->codec;
        const uint32_t generation = s->generation;
        bool progress = false;
        int i;
        while ((i = s->takeInput()) >= 0) {
            g.unlock();
            if (cb.onAsyncInputAvailable) cb.onAsyncInputAvailable(codec, user, i);
            g.lock();
            progress = true;
            if (s->quit || s->generation != generation) break;
        }
        if (s->quit || s->generation != generation) continue;
        int index = -1, err = 0;
        switch (s->takeOutput(index, err)) {
            case Got::Format: {
                // The app owns the format, as on Android.
                AMediaFormat* f = newFormat(s->outFormat);
                g.unlock();
                if (cb.onAsyncFormatChanged) {
                    cb.onAsyncFormatChanged(codec, user, f);
                } else {
                    AMediaFormat_delete(f);
                }
                g.lock();
                progress = true;
                break;
            }
            case Got::Buffer: {
                const Slot& slot = s->out[size_t(index)];
                AMediaCodecBufferInfo info{0, int32_t(slot.size), slot.timeUs, slot.flags};
                g.unlock();
                if (cb.onAsyncOutputAvailable) cb.onAsyncOutputAvailable(codec, user, index, &info);
                g.lock();
                progress = true;
                break;
            }
            case Got::Error:
                s->errorPosted = true;
                g.unlock();
                if (cb.onAsyncError) {
                    cb.onAsyncError(codec, user, statusOf(err), kActionFatal, "decoder error");
                }
                g.lock();
                progress = true;
                break;
            case Got::None:
                break;
        }
        if (!progress) s->cv.wait_for(g, std::chrono::milliseconds(2));
    }
}

}  // namespace

struct AMediaCodec {
    std::shared_ptr<State> s = std::make_shared<State>();
    std::thread thread;

    // With the state's lock held.
    void needThread() {
        if (!thread.joinable()) thread = std::thread(callbackMain, s);
    }
};

namespace {

AMediaCodec* create(const char* nameOrType, uint32_t flags) {
    if (nameOrType == nullptr || !andruna_codec_available()) return nullptr;
    uint64_t h = 0;
    const int32_t r = andruna_codec_create(nameOrType, flags, &h);
    if (r != 0) {
        __android_log_print(ANDROID_LOG_WARN, kTag, "no codec for %s (%d)", nameOrType, r);
        return nullptr;
    }
    auto* c = new AMediaCodec();
    char name[64] = {};
    andruna_codec_name(h, name, sizeof(name));
    c->s->codec = c;
    c->s->h = h;
    c->s->name = name;
    lookUp(c->s->name, c->s->video, c->s->encoder);
    return c;
}

}  // namespace

extern "C" {

AMediaCodec* AMediaCodec_createCodecByName(const char* name) {
    return create(name, ANDRUNA_CODEC_BY_NAME);
}

AMediaCodec* AMediaCodec_createDecoderByType(const char* mime) { return create(mime, 0); }

AMediaCodec* AMediaCodec_createEncoderByType(const char* mime) {
    return create(mime, ANDRUNA_CODEC_ENCODER);
}

// For system components that make codecs for an app: the host's codecs
// belong to the process in any case.
__attribute__((visibility("default"))) AMediaCodec* AMediaCodec_createCodecByNameForClient(
        const char* name, pid_t, uid_t) {
    return AMediaCodec_createCodecByName(name);
}
__attribute__((visibility("default"))) AMediaCodec* AMediaCodec_createDecoderByTypeForClient(
        const char* mime, pid_t, uid_t) {
    return AMediaCodec_createDecoderByType(mime);
}
__attribute__((visibility("default"))) AMediaCodec* AMediaCodec_createEncoderByTypeForClient(
        const char* mime, pid_t, uid_t) {
    return AMediaCodec_createEncoderByType(mime);
}

media_status_t AMediaCodec_delete(AMediaCodec* c) {
    if (c == nullptr) return AMEDIA_OK;
    {
        std::lock_guard<std::mutex> g(c->s->mu);
        c->s->quit = true;
        c->s->started = false;
        c->s->codec = nullptr;
        c->s->dropInput();
        c->s->releaseSlots();
        c->s->cv.notify_all();
    }
    if (c->thread.joinable()) {
        if (c->thread.get_id() == std::this_thread::get_id()) {
            c->thread.detach();  // deleted from a callback
        } else {
            c->thread.join();
        }
    }
    delete c;
    return AMEDIA_OK;
}

media_status_t AMediaCodec_configure(AMediaCodec* c, const AMediaFormat* format,
                                     ANativeWindow* window, AMediaCrypto* crypto, uint32_t flags) {
    if (c == nullptr || format == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    // No AMediaCrypto is ever made (mediandk_unavailable.cpp).
    if (crypto != nullptr) return AMEDIA_ERROR_UNSUPPORTED;
    if (((flags & AMEDIACODEC_CONFIGURE_FLAG_ENCODE) != 0) != c->s->encoder) {
        return AMEDIA_ERROR_INVALID_PARAMETER;
    }
    if (c->s->encoder && window != nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    android::sp<android::AMessage> message;
    android::AMediaFormat_getFormat(format, &message);
    const Bytes f = fromMessage(message);
    State& s = *c->s;
    std::lock_guard<std::mutex> g(s.mu);
    if (s.configured) return AMEDIA_ERROR_INVALID_OPERATION;
    const int32_t r = andruna_codec_configure(s.h, f.data(), uint32_t(f.size()));
    if (r != 0) {
        __android_log_print(ANDROID_LOG_WARN, kTag, "%s does not take the format (%d): %s",
                            s.name.c_str(), r, message->debugString().c_str());
        return statusOf(r);
    }
    if (window != nullptr && s.video) s.surface = VideoOut::fromWindow(window);
    s.inFormat = s.format(1);
    s.readOutputFormat();
    s.inCapacity = size_t(std::max<int64_t>(formatInt(f, "max-input-size", 0), 0));
    if (s.inCapacity == 0) {
        const int64_t w = formatInt(f, "width", 0), h = formatInt(f, "height", 0);
        s.inCapacity = s.video ? size_t(std::max<int64_t>(w * h * 3 / 4, 1 << 20)) : 64 * 1024;
    }
    s.outCapacity = outputCapacityFor(s.outFormat, s.video);
    if (s.encoder && s.video) {
        // Whole pictures in the layout of the input format.
        const size_t picture = size_t(formatInt(s.inFormat, "stride", 0) *
                                      formatInt(s.inFormat, "slice-height", 0) * 3 / 2);
        s.inCapacity = std::max(s.inCapacity, picture);
        s.outCapacity = std::max<size_t>(picture / 2, 256 * 1024);  // grows when a frame needs it
    } else if (s.encoder) {
        s.outCapacity = 16 * 1024;
    }
    s.configured = true;
    return AMEDIA_OK;
}

media_status_t AMediaCodec_start(AMediaCodec* c) {
    if (c == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    State& s = *c->s;
    std::lock_guard<std::mutex> g(s.mu);
    if (!s.configured) return AMEDIA_ERROR_INVALID_OPERATION;
    if (s.started) {
        // Callback mode: start() after flush() resumes.
        if (!s.paused) return AMEDIA_ERROR_INVALID_OPERATION;
    } else {
        s.in.assign(kInputSlots, Slot{});
        for (Slot& i : s.in) i.mem.resize(s.inCapacity);
        s.out.assign(kOutputSlots, Slot{});
        for (Slot& o : s.out) o.mem.resize(s.outCapacity);
        s.started = true;
        if (s.input) s.input->run(true);
    }
    s.paused = false;
    s.generation++;
    if (s.async) c->needThread();
    s.cv.notify_all();
    return AMEDIA_OK;
}

media_status_t AMediaCodec_stop(AMediaCodec* c) {
    if (c == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    State& s = *c->s;
    std::lock_guard<std::mutex> g(s.mu);
    // Back to the uninitialized state: configure() comes next. The host's
    // codec is configured once, so it is made again.
    s.dropInput();
    andruna_codec_close(s.h);
    s.h = 0;
    const int32_t r = andruna_codec_create(s.name.c_str(), ANDRUNA_CODEC_BY_NAME, &s.h);
    s.configured = s.started = s.paused = s.errorPosted = false;
    s.surface.reset();
    s.releaseSlots();
    s.inFormat.clear();
    s.outFormat.clear();
    s.cv.notify_all();
    return r == 0 ? AMEDIA_OK : statusOf(r);
}

media_status_t AMediaCodec_flush(AMediaCodec* c) {
    if (c == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    State& s = *c->s;
    std::lock_guard<std::mutex> g(s.mu);
    if (!s.started) return AMEDIA_ERROR_INVALID_OPERATION;
    andruna_codec_flush(s.h);
    s.releaseSlots();
    if (s.async) s.paused = true;
    s.cv.notify_all();
    return AMEDIA_OK;
}

uint8_t* AMediaCodec_getInputBuffer(AMediaCodec* c, size_t idx, size_t* out_size) {
    if (c == nullptr) return nullptr;
    State& s = *c->s;
    std::lock_guard<std::mutex> g(s.mu);
    if (!s.started || idx >= s.in.size() || (s.async && !s.in[idx].client)) return nullptr;
    if (out_size != nullptr) *out_size = s.in[idx].mem.size();
    return s.in[idx].mem.data();
}

uint8_t* AMediaCodec_getOutputBuffer(AMediaCodec* c, size_t idx, size_t* out_size) {
    if (c == nullptr) return nullptr;
    State& s = *c->s;
    std::lock_guard<std::mutex> g(s.mu);
    // A frame for a Surface has no bytes for the app.
    if (!s.started || idx >= s.out.size() || !s.out[idx].client || s.surface) return nullptr;
    if (out_size != nullptr) *out_size = s.out[idx].size;
    return s.out[idx].mem.data();
}

ssize_t AMediaCodec_dequeueInputBuffer(AMediaCodec* c, int64_t timeoutUs) {
    if (c == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    State& s = *c->s;
    std::unique_lock<std::mutex> g(s.mu);
    if (!s.started || s.async) return AMEDIA_ERROR_INVALID_OPERATION;
    const uint32_t generation = s.generation;
    const int64_t end = timeoutUs < 0 ? INT64_MAX : nowUs() + timeoutUs;
    while (true) {
        const int i = s.takeInput();
        if (i >= 0) return i;
        if (nowUs() >= end) return AMEDIACODEC_INFO_TRY_AGAIN_LATER;
        s.cv.wait_for(g, std::chrono::milliseconds(2));
        if (s.generation != generation) return AMEDIACODEC_INFO_TRY_AGAIN_LATER;
    }
}

media_status_t AMediaCodec_queueInputBuffer(AMediaCodec* c, size_t idx, off_t offset, size_t size,
                                            uint64_t time, uint32_t flags) {
    if (c == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    State& s = *c->s;
    std::lock_guard<std::mutex> g(s.mu);
    if (!s.started || idx >= s.in.size() || !s.in[idx].client) return AMEDIA_ERROR_INVALID_OPERATION;
    Slot& i = s.in[idx];
    if (offset < 0 || size > i.mem.size() || size_t(offset) > i.mem.size() - size) {
        return AMEDIA_ERROR_UNKNOWN;  // what AOSP's translate_error makes of -EINVAL
    }
    const int32_t r = andruna_codec_queue(s.h, i.mem.data() + offset, uint32_t(size), int64_t(time),
                                          flags);
    i.client = false;
    s.cv.notify_all();
    return r < 0 ? statusOf(r) : AMEDIA_OK;
}

media_status_t AMediaCodec_queueSecureInputBuffer(AMediaCodec*, size_t, off_t,
                                                  AMediaCodecCryptoInfo*, uint64_t, uint32_t) {
    return AMEDIA_ERROR_UNSUPPORTED;
}

ssize_t AMediaCodec_dequeueOutputBuffer(AMediaCodec* c, AMediaCodecBufferInfo* info,
                                        int64_t timeoutUs) {
    if (c == nullptr || info == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    State& s = *c->s;
    std::unique_lock<std::mutex> g(s.mu);
    if (!s.started || s.async) return AMEDIA_ERROR_INVALID_OPERATION;
    const uint32_t generation = s.generation;
    const int64_t end = timeoutUs < 0 ? INT64_MAX : nowUs() + timeoutUs;
    while (true) {
        int index = -1, err = 0;
        switch (s.takeOutput(index, err)) {
            case Got::Format: return AMEDIACODEC_INFO_OUTPUT_FORMAT_CHANGED;
            case Got::Error: return statusOf(err);
            case Got::Buffer: {
                const Slot& o = s.out[size_t(index)];
                *info = {0, int32_t(o.size), o.timeUs, o.flags};
                return index;
            }
            case Got::None: break;
        }
        if (nowUs() >= end) return AMEDIACODEC_INFO_TRY_AGAIN_LATER;
        s.cv.wait_for(g, std::chrono::milliseconds(1));
        if (s.generation != generation) return AMEDIACODEC_INFO_TRY_AGAIN_LATER;
    }
}

AMediaFormat* AMediaCodec_getOutputFormat(AMediaCodec* c) {
    if (c == nullptr) return nullptr;
    std::lock_guard<std::mutex> g(c->s->mu);
    return newFormat(c->s->outFormat);
}

AMediaFormat* AMediaCodec_getInputFormat(AMediaCodec* c) {
    if (c == nullptr) return nullptr;
    std::lock_guard<std::mutex> g(c->s->mu);
    return newFormat(c->s->configured ? c->s->format(1) : Bytes());
}

AMediaFormat* AMediaCodec_getBufferFormat(AMediaCodec* c, size_t) {
    return AMediaCodec_getOutputFormat(c);
}

media_status_t AMediaCodec_getName(AMediaCodec* c, char** out_name) {
    if (out_name == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    *out_name = nullptr;
    if (c == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    *out_name = strdup(c->s->name.c_str());
    return *out_name != nullptr ? AMEDIA_OK : AMEDIA_ERROR_UNKNOWN;
}

void AMediaCodec_releaseName(AMediaCodec*, char* name) { free(name); }

static media_status_t releaseOutput(AMediaCodec* c, size_t idx, bool render) {
    if (c == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    State& s = *c->s;
    std::lock_guard<std::mutex> g(s.mu);
    if (!s.started || idx >= s.out.size() || !s.out[idx].client) return AMEDIA_ERROR_INVALID_OPERATION;
    Slot& o = s.out[idx];
    if (render && s.surface && o.size > 0 &&
        s.surface->render(o.mem.data(), o.size, o.timeUs * 1000) && s.rendered != nullptr) {
        s.renderedFrames.emplace_back(o.timeUs, monotonicNs());
        c->needThread();
    }
    o.client = false;
    if (o.mem.size() < s.outCapacity) o.mem.resize(s.outCapacity);
    s.cv.notify_all();
    return AMEDIA_OK;
}

media_status_t AMediaCodec_releaseOutputBuffer(AMediaCodec* c, size_t idx, bool render) {
    return releaseOutput(c, idx, render);
}

// Drawn at once (quality debt: no scheduling at the time given).
media_status_t AMediaCodec_releaseOutputBufferAtTime(AMediaCodec* c, size_t idx, int64_t) {
    return releaseOutput(c, idx, true);
}

media_status_t AMediaCodec_setOutputSurface(AMediaCodec* c, ANativeWindow* window) {
    if (c == nullptr || window == nullptr) return AMEDIA_ERROR_UNKNOWN;
    State& s = *c->s;
    std::lock_guard<std::mutex> g(s.mu);
    if (!s.surface) return AMEDIA_ERROR_INVALID_OPERATION;
    auto surface = VideoOut::fromWindow(window);
    if (!surface) return AMEDIA_ERROR_UNKNOWN;
    s.surface = std::move(surface);
    s.surface->setFormat(s.outFormat);
    return AMEDIA_OK;
}

media_status_t AMediaCodec_createInputSurface(AMediaCodec* c, ANativeWindow** surface) {
    if (c == nullptr || surface == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    *surface = nullptr;
    State& s = *c->s;
    std::lock_guard<std::mutex> g(s.mu);
    if (!s.wantsInput()) return AMEDIA_ERROR_INVALID_OPERATION;
    auto in = InputSurface::create(0, 0);
    if (!in) return AMEDIA_ERROR_UNSUPPORTED;
    in->attach(s.h, InputSurface::layoutOf(s.inFormat));
    *surface = in->window();
    s.input = std::move(in);
    return AMEDIA_OK;
}

media_status_t AMediaCodec_createPersistentInputSurface(ANativeWindow** surface) {
    if (surface == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    *surface = nullptr;
    auto in = InputSurface::create(0, 0);
    if (!in) return AMEDIA_ERROR_UNSUPPORTED;
    *surface = in->window();
    std::lock_guard<std::mutex> g(gPersistentMu);
    gPersistent[*surface] = std::move(in);
    return AMEDIA_OK;
}

media_status_t AMediaCodec_setInputSurface(AMediaCodec* c, ANativeWindow* surface) {
    if (c == nullptr || surface == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    std::shared_ptr<InputSurface> in;
    {
        std::lock_guard<std::mutex> g(gPersistentMu);
        const auto it = gPersistent.find(surface);
        if (it == gPersistent.end()) return AMEDIA_ERROR_INVALID_PARAMETER;
        in = it->second;
    }
    State& s = *c->s;
    std::lock_guard<std::mutex> g(s.mu);
    if (!s.wantsInput()) return AMEDIA_ERROR_INVALID_OPERATION;
    in->attach(s.h, InputSurface::layoutOf(s.inFormat));
    s.input = std::move(in);
    return AMEDIA_OK;
}

media_status_t AMediaCodec_signalEndOfInputStream(AMediaCodec* c) {
    if (c == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    State& s = *c->s;
    std::lock_guard<std::mutex> g(s.mu);
    return s.started && s.input && s.input->endOfStream() ? AMEDIA_OK
                                                          : AMEDIA_ERROR_INVALID_OPERATION;
}

media_status_t AMediaCodec_setParameters(AMediaCodec* c, const AMediaFormat* params) {
    if (c == nullptr || params == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    // Hints to the codec; what it does not know is ignored, as on Android.
    android::sp<android::AMessage> message;
    android::AMediaFormat_getFormat(params, &message);
    const Bytes f = fromMessage(message);
    std::lock_guard<std::mutex> g(c->s->mu);
    if (c->s->started && andruna_codec_parameters != nullptr) {
        andruna_codec_parameters(c->s->h, f.data(), uint32_t(f.size()));
    }
    return AMEDIA_OK;
}

media_status_t AMediaCodec_setAsyncNotifyCallback(AMediaCodec* c,
                                                  AMediaCodecOnAsyncNotifyCallback callback,
                                                  void* userdata) {
    if (c == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    State& s = *c->s;
    std::lock_guard<std::mutex> g(s.mu);
    if (s.started) return AMEDIA_ERROR_INVALID_OPERATION;
    s.callback = callback;
    s.userdata = userdata;
    s.async = true;
    return AMEDIA_OK;
}

media_status_t AMediaCodec_setOnFrameRenderedCallback(AMediaCodec* c,
                                                      AMediaCodecOnFrameRendered callback,
                                                      void* userdata) {
    if (c == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    std::lock_guard<std::mutex> g(c->s->mu);
    c->s->rendered = callback;
    c->s->renderedUserdata = userdata;
    return AMEDIA_OK;
}

media_status_t AMediaCodec_releaseCrypto(AMediaCodec* c) {
    return c == nullptr ? AMEDIA_ERROR_INVALID_PARAMETER : AMEDIA_OK;
}

bool AMediaCodecActionCode_isRecoverable(int32_t actionCode) {
    return actionCode == kActionRecoverable;
}

bool AMediaCodecActionCode_isTransient(int32_t actionCode) {
    return actionCode == kActionTransient;
}

// ---------------------------------------------------------------------
// AMediaCodecCryptoInfo: a description the app makes; nothing here needs a
// DRM plugin.

struct AMediaCodecCryptoInfo {
    int numsubsamples;
    uint8_t key[16];
    uint8_t iv[16];
    cryptoinfo_mode_t mode;
    cryptoinfo_pattern_t pattern;
    std::vector<size_t> clear;
    std::vector<size_t> encrypted;
};

AMediaCodecCryptoInfo* AMediaCodecCryptoInfo_new(int numsubsamples, uint8_t key[16], uint8_t iv[16],
                                                 cryptoinfo_mode_t mode, size_t* clearbytes,
                                                 size_t* encryptedbytes) {
    if (numsubsamples < 0) return nullptr;
    auto* ci = new AMediaCodecCryptoInfo{};
    ci->numsubsamples = numsubsamples;
    memcpy(ci->key, key, 16);
    memcpy(ci->iv, iv, 16);
    ci->mode = mode;
    ci->clear.assign(clearbytes, clearbytes + numsubsamples);
    ci->encrypted.assign(encryptedbytes, encryptedbytes + numsubsamples);
    return ci;
}

media_status_t AMediaCodecCryptoInfo_delete(AMediaCodecCryptoInfo* ci) {
    delete ci;
    return AMEDIA_OK;
}

void AMediaCodecCryptoInfo_setPattern(AMediaCodecCryptoInfo* ci, cryptoinfo_pattern_t* pattern) {
    ci->pattern = *pattern;
}

size_t AMediaCodecCryptoInfo_getNumSubSamples(AMediaCodecCryptoInfo* ci) {
    return size_t(ci->numsubsamples);
}

static media_status_t copyOut(AMediaCodecCryptoInfo* ci, void* dst, const void* src, size_t bytes) {
    if (ci == nullptr) return AMEDIA_ERROR_INVALID_OBJECT;
    if (dst == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    if (bytes != 0) memcpy(dst, src, bytes);
    return AMEDIA_OK;
}

media_status_t AMediaCodecCryptoInfo_getKey(AMediaCodecCryptoInfo* ci, uint8_t* dst) {
    return copyOut(ci, dst, ci ? ci->key : nullptr, 16);
}

media_status_t AMediaCodecCryptoInfo_getIV(AMediaCodecCryptoInfo* ci, uint8_t* dst) {
    return copyOut(ci, dst, ci ? ci->iv : nullptr, 16);
}

cryptoinfo_mode_t AMediaCodecCryptoInfo_getMode(AMediaCodecCryptoInfo* ci) {
    return ci == nullptr ? cryptoinfo_mode_t(AMEDIA_ERROR_INVALID_OBJECT) : ci->mode;
}

media_status_t AMediaCodecCryptoInfo_getClearBytes(AMediaCodecCryptoInfo* ci, size_t* dst) {
    return copyOut(ci, dst, ci ? ci->clear.data() : nullptr, ci ? ci->clear.size() * sizeof(size_t) : 0);
}

media_status_t AMediaCodecCryptoInfo_getEncryptedBytes(AMediaCodecCryptoInfo* ci, size_t* dst) {
    return copyOut(ci, dst, ci ? ci->encrypted.data() : nullptr,
                   ci ? ci->encrypted.size() * sizeof(size_t) : 0);
}

#define KEY extern __attribute__((visibility("default"))) const char*
KEY AMEDIACODEC_KEY_HDR10_PLUS_INFO;
KEY AMEDIACODEC_KEY_LOW_LATENCY;
KEY AMEDIACODEC_KEY_OFFSET_TIME;
KEY AMEDIACODEC_KEY_REQUEST_SYNC_FRAME;
KEY AMEDIACODEC_KEY_SUSPEND;
KEY AMEDIACODEC_KEY_SUSPEND_TIME;
KEY AMEDIACODEC_KEY_VIDEO_BITRATE;
#undef KEY
const char* AMEDIACODEC_KEY_HDR10_PLUS_INFO = "hdr10-plus-info";
const char* AMEDIACODEC_KEY_LOW_LATENCY = "low-latency";
const char* AMEDIACODEC_KEY_OFFSET_TIME = "time-offset-us";
const char* AMEDIACODEC_KEY_REQUEST_SYNC_FRAME = "request-sync";
const char* AMEDIACODEC_KEY_SUSPEND = "drop-input-frames";
const char* AMEDIACODEC_KEY_SUSPEND_TIME = "drop-start-time-us";
const char* AMEDIACODEC_KEY_VIDEO_BITRATE = "video-bitrate";

}  // extern "C"
