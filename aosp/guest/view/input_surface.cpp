// Andruna: andruna_input_surface.h on a libgui BufferQueue and CpuConsumer.

#include "andruna_input_surface.h"

#include <gui/CpuConsumer.h>
#include <gui/Surface.h>
#include <log/log.h>
#include <system/window.h>
#include <ui/PixelFormat.h>

#include <mutex>

using android::CpuConsumer;
using android::sp;

namespace {

struct InputSurface : public CpuConsumer::FrameAvailableListener {
    sp<CpuConsumer> consumer;
    sp<android::Surface> surface;
    andruna_input_picture_fn fn = nullptr;
    void* user = nullptr;
    std::mutex mu;  // held while pictures are delivered
    bool running = false;

    void onFrameAvailable(const android::BufferItem&) override { deliver(); }

    void deliver() {
        std::lock_guard<std::mutex> g(mu);
        while (running) {
            CpuConsumer::LockedBuffer b;
            // BAD_VALUE: none left.
            if (consumer->lockNextBuffer(&b) != android::OK) return;
            const uint32_t pixel = android::bytesPerPixel(b.format);
            const android::Rect whole(int32_t(b.width), int32_t(b.height));
            android::Rect crop = whole;
            if (!b.crop.isEmpty() && !b.crop.intersect(whole, &crop)) crop = whole;
            if (pixel != 0 && b.data != nullptr) {
                andruna_input_picture p{};
                p.stride = b.stride * pixel;
                p.pixels = b.data + size_t(crop.top) * p.stride + size_t(crop.left) * pixel;
                p.format = b.format;
                p.width = crop.getWidth();
                p.height = crop.getHeight();
                p.transform = b.transform;
                p.time_ns = b.timestamp;
                fn(user, &p);
            } else {
                ALOGW("input surface: a picture of format %#x is left out", b.format);
            }
            consumer->unlockBuffer(b);
        }
    }
};

InputSurface* get(void* s) { return static_cast<InputSurface*>(s); }

}  // namespace

#define ANDRUNA_INPUT_EXPORT extern "C" __attribute__((visibility("default")))

ANDRUNA_INPUT_EXPORT void* andruna_input_surface_create(int32_t width, int32_t height,
                                                        andruna_input_picture_fn fn, void* user) {
    auto [consumer, surface] = CpuConsumer::create(1);
    if (consumer == nullptr || surface == nullptr) return nullptr;
    consumer->setName(android::String8("andruna-input-surface"));
    consumer->setDefaultBufferSize(uint32_t(width), uint32_t(height));
    consumer->setDefaultBufferFormat(android::PIXEL_FORMAT_RGBA_8888);
    sp<InputSurface> s = sp<InputSurface>::make();
    s->consumer = consumer;
    s->surface = surface;
    s->fn = fn;
    s->user = user;
    // The consumer keeps the listener weakly.
    consumer->setFrameAvailableListener(s);
    s->incStrong(s.get());
    return s.get();
}

ANDRUNA_INPUT_EXPORT ANativeWindow* andruna_input_surface_window(void* surface) {
    ANativeWindow* w = get(surface)->surface.get();
    w->common.incRef(&w->common);
    return w;
}

extern "C" jobject andruna_view_surface_object(JNIEnv* env, ANativeWindow* window);

ANDRUNA_INPUT_EXPORT jobject andruna_input_surface_object(JNIEnv* env, void* surface) {
    return andruna_view_surface_object(env, get(surface)->surface.get());
}

ANDRUNA_INPUT_EXPORT void andruna_input_surface_size(void* surface, int32_t width, int32_t height) {
    get(surface)->consumer->setDefaultBufferSize(uint32_t(width), uint32_t(height));
}

ANDRUNA_INPUT_EXPORT void andruna_input_surface_run(void* surface, int32_t on) {
    InputSurface* s = get(surface);
    {
        std::lock_guard<std::mutex> g(s->mu);
        s->running = on != 0;
    }
    if (on) s->deliver();
}

ANDRUNA_INPUT_EXPORT void andruna_input_surface_close(void* surface) {
    InputSurface* s = get(surface);
    andruna_input_surface_run(surface, 0);
    s->consumer->abandon();
    s->decStrong(s);
}
