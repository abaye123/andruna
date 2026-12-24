// Andruna: what the camera natives share (ADR 0151). See camera_common.h.

#include "camera_common.h"

#include <android/log.h>
#include <android_runtime/AndroidRuntime.h>
#include <dlfcn.h>
#include <pthread.h>

#undef LOG_TAG
#define LOG_TAG "AndrunaCamera"
#define LOGE(...) __android_log_print(ANDROID_LOG_ERROR, LOG_TAG, __VA_ARGS__)

namespace andruna_camera {

const std::vector<Camera>& cameras() {
    static std::vector<Camera> list = [] {
        std::vector<Camera> v;
        if (!andruna_camera_available()) return v;
        andruna_camera_info infos[16];
        int32_t n = andruna_camera_list(infos, 16);
        for (int32_t i = 0; i < n && i < 16; i++) {
            Camera c;
            c.info = infos[i];
            c.info.name[sizeof(c.info.name) - 1] = 0;
            andruna_camera_mode modes[64];
            int32_t m = andruna_camera_modes(infos[i].id, modes, 64);
            for (int32_t k = 0; k < m && k < 64; k++) c.modes.push_back(modes[k]);
            if (!c.modes.empty()) v.push_back(c);
        }
        return v;
    }();
    return list;
}

ANativeWindow* surfaceWindow(JNIEnv* env, jobject surface) {
    using Fn = ANativeWindow* (*)(JNIEnv*, jobject);
    static Fn fn = [] {
        void* view = dlopen("libandruna_view.so", RTLD_NOW | RTLD_NOLOAD);
        Fn f = view != nullptr
                ? reinterpret_cast<Fn>(dlsym(view, "andruna_view_surface_window"))
                : nullptr;
        if (f == nullptr) LOGE("libandruna_view.so is not loaded: no windows for the camera");
        return f;
    }();
    if (fn == nullptr || surface == nullptr) return nullptr;
    // The view natives return the window with one reference for the caller.
    ANativeWindow* w = fn(env, surface);
    // A consumer that stops taking buffers (a SurfaceTexture nobody
    // updates) must not block the camera's thread: a frame without a free
    // buffer is dropped, as the camera service drops it.
    if (w != nullptr) {
        w->perform(w, NATIVE_WINDOW_SET_DEQUEUE_TIMEOUT, static_cast<int64_t>(200000000));
    }
    return w;
}

jobject surfaceObject(JNIEnv* env, ANativeWindow* w) {
    using Fn = jobject (*)(JNIEnv*, ANativeWindow*);
    static Fn fn = [] {
        void* view = dlopen("libandruna_view.so", RTLD_NOW | RTLD_NOLOAD);
        Fn f = view != nullptr
                ? reinterpret_cast<Fn>(dlsym(view, "andruna_view_surface_object"))
                : nullptr;
        if (f == nullptr) LOGE("libandruna_view.so is not loaded: no Surface objects");
        return f;
    }();
    return fn != nullptr && w != nullptr ? fn(env, w) : nullptr;
}

void releaseWindow(ANativeWindow* w) {
    if (w != nullptr) w->common.decRef(&w->common);
}

jobject surfaceOfTexture(JNIEnv* env, jobject surfaceTexture) {
    jclass c = env->FindClass("android/view/Surface");
    if (c == nullptr) {
        env->ExceptionClear();
        return nullptr;
    }
    jmethodID init = env->GetMethodID(c, "<init>", "(Landroid/graphics/SurfaceTexture;)V");
    jobject s = init != nullptr ? env->NewObject(c, init, surfaceTexture) : nullptr;
    if (env->ExceptionCheck()) {
        env->ExceptionClear();
        s = nullptr;
    }
    env->DeleteLocalRef(c);
    return s;
}

namespace {

inline int clamp255(int v) {
    return v < 0 ? 0 : (v > 255 ? 255 : v);
}

// BT.601 limited range.
inline void yuvToRgb(int y, int u, int v, int* r, int* g, int* b) {
    int c = (y - 16) * 298;
    if (c < 0) c = 0;
    int d = u - 128, e = v - 128;
    *r = clamp255((c + 409 * e + 128) >> 8);
    *g = clamp255((c - 100 * d - 208 * e + 128) >> 8);
    *b = clamp255((c + 516 * d + 128) >> 8);
}

}  // namespace

bool drawFrame(ANativeWindow* w, const uint8_t* nv12, int width, int height, int rotation,
               bool mirror) {
    if (w == nullptr || nv12 == nullptr || width <= 0 || height <= 0) return false;
    ANativeWindow_Buffer buf;
    memset(&buf, 0, sizeof(buf));
    if (w->perform(w, NATIVE_WINDOW_LOCK, &buf, static_cast<ARect*>(nullptr)) != 0) {
        return false;
    }
    const int fmt = buf.format;
    if (fmt != WINDOW_FORMAT_RGBA_8888 && fmt != WINDOW_FORMAT_RGBX_8888 &&
        fmt != WINDOW_FORMAT_RGB_565 && fmt != HAL_PIXEL_FORMAT_BGRA_8888 &&
        fmt != HAL_PIXEL_FORMAT_IMPLEMENTATION_DEFINED) {
        w->perform(w, NATIVE_WINDOW_UNLOCK_AND_POST);
        return false;
    }
    const int bw = buf.width, bh = buf.height;
    const bool swap = rotation == 90 || rotation == 270;
    const int rw = swap ? height : width, rh = swap ? width : height;
    std::vector<int> cols(bw > 0 ? bw : 0), rows(bh > 0 ? bh : 0);
    for (int x = 0; x < bw; x++) {
        int u = static_cast<int>(static_cast<int64_t>(x) * rw / bw);
        cols[x] = mirror ? rw - 1 - u : u;
    }
    for (int y = 0; y < bh; y++) rows[y] = static_cast<int>(static_cast<int64_t>(y) * rh / bh);
    const uint8_t* uvPlane = nv12 + static_cast<size_t>(width) * height;
    uint8_t* bits = static_cast<uint8_t*>(buf.bits);
    const int bpp = fmt == WINDOW_FORMAT_RGB_565 ? 2 : 4;
    for (int y = 0; y < bh && bits != nullptr; y++) {
        uint8_t* row = bits + static_cast<size_t>(y) * buf.stride * bpp;
        const int v = rows[y];
        for (int x = 0; x < bw; x++) {
            const int u = cols[x];
            int sx, sy;
            switch (rotation) {
                case 90: sx = v; sy = height - 1 - u; break;
                case 180: sx = width - 1 - u; sy = height - 1 - v; break;
                case 270: sx = width - 1 - v; sy = u; break;
                default: sx = u; sy = v; break;
            }
            const int Y = nv12[static_cast<size_t>(sy) * width + sx];
            const uint8_t* uv = uvPlane + static_cast<size_t>(sy / 2) * width + (sx & ~1);
            int r, g, b;
            yuvToRgb(Y, uv[0], uv[1], &r, &g, &b);
            if (bpp == 2) {
                uint16_t p = static_cast<uint16_t>(((r >> 3) << 11) | ((g >> 2) << 5) | (b >> 3));
                memcpy(row + x * 2, &p, 2);
            } else if (fmt == HAL_PIXEL_FORMAT_BGRA_8888) {
                uint8_t* p = row + x * 4;
                p[0] = static_cast<uint8_t>(b);
                p[1] = static_cast<uint8_t>(g);
                p[2] = static_cast<uint8_t>(r);
                p[3] = 255;
            } else {
                uint8_t* p = row + x * 4;
                p[0] = static_cast<uint8_t>(r);
                p[1] = static_cast<uint8_t>(g);
                p[2] = static_cast<uint8_t>(b);
                p[3] = 255;
            }
        }
    }
    const bool posted = w->perform(w, NATIVE_WINDOW_UNLOCK_AND_POST) == 0;
    // The first lock connected the window to the CPU; the dequeue timeout
    // set before that may not have reached its buffer queue.
    w->perform(w, NATIVE_WINDOW_SET_DEQUEUE_TIMEOUT, static_cast<int64_t>(200000000));
    return posted;
}

void disconnectWindow(ANativeWindow* w) {
    if (w != nullptr) native_window_api_disconnect(w, NATIVE_WINDOW_API_CPU);
}

void nv12ToNv21(const uint8_t* src, int w, int h, uint8_t* dst) {
    const size_t ySize = static_cast<size_t>(w) * h;
    memcpy(dst, src, ySize);
    const uint8_t* s = src + ySize;
    uint8_t* d = dst + ySize;
    const size_t chroma = static_cast<size_t>(w) * (h / 2);
    for (size_t i = 0; i + 1 < chroma; i += 2) {
        d[i] = s[i + 1];
        d[i + 1] = s[i];
    }
}

static inline int align16(int v) {
    return (v + 15) & ~15;
}

size_t yv12Size(int w, int h) {
    const size_t ys = static_cast<size_t>(align16(w)) * h;
    const size_t cs = static_cast<size_t>(align16(w / 2)) * (h / 2);
    return ys + 2 * cs;
}

void nv12ToYv12(const uint8_t* src, int w, int h, uint8_t* dst) {
    const int yStride = align16(w), cStride = align16(w / 2);
    for (int y = 0; y < h; y++) memcpy(dst + static_cast<size_t>(y) * yStride, src + static_cast<size_t>(y) * w, w);
    uint8_t* v = dst + static_cast<size_t>(yStride) * h;
    uint8_t* u = v + static_cast<size_t>(cStride) * (h / 2);
    const uint8_t* uv = src + static_cast<size_t>(w) * h;
    for (int y = 0; y < h / 2; y++) {
        for (int x = 0; x < w / 2; x++) {
            u[static_cast<size_t>(y) * cStride + x] = uv[static_cast<size_t>(y) * w + 2 * x];
            v[static_cast<size_t>(y) * cStride + x] = uv[static_cast<size_t>(y) * w + 2 * x + 1];
        }
    }
}

void nv12ToPlanes(const uint8_t* src, int w, int h, uint8_t* yp, int yStride, uint8_t* cb,
                  uint8_t* cr, int cStride, int cPixelStride) {
    for (int y = 0; y < h; y++) memcpy(yp + static_cast<size_t>(y) * yStride, src + static_cast<size_t>(y) * w, w);
    const uint8_t* uv = src + static_cast<size_t>(w) * h;
    for (int y = 0; y < h / 2; y++) {
        for (int x = 0; x < w / 2; x++) {
            const size_t o = static_cast<size_t>(y) * cStride + static_cast<size_t>(x) * cPixelStride;
            cb[o] = uv[static_cast<size_t>(y) * w + 2 * x];
            cr[o] = uv[static_cast<size_t>(y) * w + 2 * x + 1];
        }
    }
}

size_t setJpegRotation(std::vector<uint8_t>* jpeg, size_t size, int degrees) {
    const int turn = ((degrees % 360) + 360) % 360;
    const uint8_t orientation = turn == 90 ? 6 : turn == 180 ? 3 : turn == 270 ? 8 : 0;
    if (orientation == 0 || size < 2 || size > jpeg->size() || (*jpeg)[0] != 0xff ||
        (*jpeg)[1] != 0xd8) {
        return size;
    }
    // APP1: "Exif", a big-endian TIFF header, and one directory with one
    // entry, 0x0112 (Orientation), a SHORT.
    const uint8_t app1[] = {0xff, 0xe1, 0x00, 0x22,        'E',  'x',  'i',  'f',  0x00,
                            0x00, 'M',  'M',  0x00,        0x2a, 0x00, 0x00, 0x00, 0x08,
                            0x00, 0x01, 0x01, 0x12,        0x00, 0x03, 0x00, 0x00, 0x00,
                            0x01, 0x00, orientation, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00};
    static_assert(sizeof(app1) == 2 + 0x22);
    jpeg->resize(size);
    jpeg->insert(jpeg->begin() + 2, app1, app1 + sizeof(app1));
    return jpeg->size();
}

namespace {
pthread_key_t gDetachKey;
pthread_once_t gDetachOnce = PTHREAD_ONCE_INIT;

void detach(void*) {
    JavaVM* vm = android::AndroidRuntime::getJavaVM();
    if (vm != nullptr) vm->DetachCurrentThread();
}
}  // namespace

JNIEnv* threadEnv() {
    JavaVM* vm = android::AndroidRuntime::getJavaVM();
    if (vm == nullptr) return nullptr;
    JNIEnv* env = nullptr;
    if (vm->GetEnv(reinterpret_cast<void**>(&env), JNI_VERSION_1_6) == JNI_OK) return env;
    JavaVMAttachArgs args = {JNI_VERSION_1_6, "AndrunaCamera", nullptr};
    if (vm->AttachCurrentThread(&env, &args) != JNI_OK) return nullptr;
    pthread_once(&gDetachOnce, [] { pthread_key_create(&gDetachKey, detach); });
    pthread_setspecific(gDetachKey, reinterpret_cast<void*>(1));
    return env;
}

}  // namespace andruna_camera
