// Andruna: input_surface.h.

#include "input_surface.h"

#include <android/log.h>
#include <dlfcn.h>
#include <time.h>

#include "../view/andruna_input_surface.h"
#include "../jni/media_common.h"
#include "andruna_codec.h"

namespace andruna_media {
namespace {

constexpr const char* kTag = "AndrunaInputSurface";
// Pictures an encoder may be behind before the producer waits for it, and
// how long it waits at most for one of them.
constexpr uint32_t kAhead = 4;
constexpr int kWaitMs = 2000;

struct View {
    andruna_input_surface_create_fn create = nullptr;
    andruna_input_surface_window_fn window = nullptr;
    andruna_input_surface_object_fn object = nullptr;
    andruna_input_surface_size_fn size = nullptr;
    andruna_input_surface_run_fn run = nullptr;
    andruna_input_surface_close_fn close = nullptr;
};

const View& view() {
    static const View v = [] {
        View v;
        void* lib = dlopen("libandruna_view.so", RTLD_NOW);
        if (lib == nullptr) return v;
        v.window = reinterpret_cast<andruna_input_surface_window_fn>(
                dlsym(lib, "andruna_input_surface_window"));
        v.object = reinterpret_cast<andruna_input_surface_object_fn>(
                dlsym(lib, "andruna_input_surface_object"));
        v.size = reinterpret_cast<andruna_input_surface_size_fn>(
                dlsym(lib, "andruna_input_surface_size"));
        v.run = reinterpret_cast<andruna_input_surface_run_fn>(
                dlsym(lib, "andruna_input_surface_run"));
        v.close = reinterpret_cast<andruna_input_surface_close_fn>(
                dlsym(lib, "andruna_input_surface_close"));
        if (v.window && v.object && v.size && v.run && v.close) {
            v.create = reinterpret_cast<andruna_input_surface_create_fn>(
                    dlsym(lib, "andruna_input_surface_create"));
        }
        return v;
    }();
    return v;
}

}  // namespace

std::shared_ptr<InputSurface> InputSurface::create(int32_t width, int32_t height) {
    if (view().create == nullptr || andruna_media_rgb_to_nv12 == nullptr) return nullptr;
    std::shared_ptr<InputSurface> s(new InputSurface());
    s->view_ = view().create(width > 0 ? width : 1, height > 0 ? height : 1, picture, s.get());
    return s->view_ != nullptr ? s : nullptr;
}

InputSurface::~InputSurface() {
    if (view_ != nullptr) view().close(view_);
}

ANativeWindow* InputSurface::window() const { return view().window(view_); }

jobject InputSurface::object(JNIEnv* env) const { return view().object(env, view_); }

InputLayout InputSurface::layoutOf(const std::vector<uint8_t>& format) {
    InputLayout l;
    l.width = int32_t(formatInt(format, "width", 0));
    l.height = int32_t(formatInt(format, "height", 0));
    l.stride = int32_t(formatInt(format, "stride", l.width));
    l.slice_height = int32_t(formatInt(format, "slice-height", l.height));
    l.bt709 = formatInt(format, "color-standard", 0) == 1;
    l.full_range = formatInt(format, "color-range", 0) == 1;
    return l;
}

void InputSurface::attach(uint64_t codec, const InputLayout& layout) {
    view().size(view_, layout.width, layout.height);
    std::lock_guard<std::mutex> g(mu_);
    codec_ = codec;
    layout_ = layout;
    nv12_.assign(size_t(layout.stride) * size_t(layout.slice_height) * 3 / 2, 0);
    last_ = INT64_MIN;
    offset_ = 0;
    suspended_ = ended_ = false;
}

void InputSurface::detach() {
    run(false);
    std::lock_guard<std::mutex> g(mu_);
    codec_ = 0;
}

void InputSurface::run(bool on) { view().run(view_, on ? 1 : 0); }

void InputSurface::suspend(bool on) {
    std::lock_guard<std::mutex> g(mu_);
    suspended_ = on;
}

void InputSurface::offset(int64_t us) {
    std::lock_guard<std::mutex> g(mu_);
    offset_ = us;
}

void InputSurface::startAt(int64_t us) {
    std::lock_guard<std::mutex> g(mu_);
    offset_ = -us;
    if (last_ < 0) last_ = -1;
    suspended_ = false;
}

bool InputSurface::endOfStream() {
    std::lock_guard<std::mutex> g(mu_);
    if (codec_ == 0) return false;
    if (!ended_) {
        ended_ = true;
        andruna_codec_queue(codec_, nullptr, 0, last_ == INT64_MIN ? 0 : last_,
                            ANDRUNA_CODEC_FLAG_END_OF_STREAM);
    }
    return true;
}

void InputSurface::picture(void* self, const andruna_input_picture* p) {
    static_cast<InputSurface*>(self)->take(*p);
}

void InputSurface::take(const andruna_input_picture& p) {
    std::lock_guard<std::mutex> g(mu_);
    if (codec_ == 0 || suspended_ || ended_) return;
    const int64_t timeUs = p.time_ns / 1000 + offset_;
    // As Android's encoders: times that do not go forward are left out.
    if (timeUs <= last_) return;
    andruna_rgb rgb{};
    rgb.size = sizeof rgb;
    rgb.width = uint32_t(p.width);
    rgb.height = uint32_t(p.height);
    rgb.stride = p.stride;
    rgb.format = uint32_t(p.format);
    rgb.transform = p.transform;
    andruna_nv12 out{};
    out.size = sizeof out;
    out.width = uint32_t(layout_.width);
    out.height = uint32_t(layout_.height);
    out.stride = uint32_t(layout_.stride);
    out.slice_height = uint32_t(layout_.slice_height);
    out.flags = (layout_.bt709 ? ANDRUNA_NV12_BT709 : 0) |
                (layout_.full_range ? ANDRUNA_NV12_FULL_RANGE : 0);
    if (andruna_media_rgb_to_nv12(p.pixels, &rgb, nv12_.data(), nv12_.size(), &out) != 0) {
        if (!warned_) {
            warned_ = true;
            __android_log_print(ANDROID_LOG_WARN, kTag, "a picture %dx%d of format %#x is left out",
                                p.width, p.height, p.format);
        }
        return;
    }
    // The encoder works without the app taking its output, so this ends.
    uint32_t pending = 0, ready = 0;
    for (int ms = 0; ms < kWaitMs; ++ms) {
        if (andruna_codec_status(codec_, &pending, &ready) != 0 || pending < kAhead) break;
        const timespec t{0, 1000000};
        nanosleep(&t, nullptr);
    }
    last_ = timeUs;
    andruna_codec_queue(codec_, nv12_.data(), uint32_t(nv12_.size()), timeUs, 0);
}

}  // namespace andruna_media
