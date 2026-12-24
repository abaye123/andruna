// Andruna: the natives of Camera2 on the PC's cameras (ADR 0156).
//
// - android.hardware.camera2.utils.SurfaceUtils: the size, format,
//   dataspace and consumer usage of an output Surface, queried from its
//   ANativeWindow as AOSP's natives do.
// - android.hardware.camera2.impl.AndrunaCameraNative: what the in-process
//   camera device (AndrunaCameraDevice.java) needs from the host: the
//   cameras and their Media Foundation modes, opening one through sysd
//   (which checks CAMERA), its NV12 frames, and delivering a frame to an
//   output: drawn into a window (a SurfaceTexture's, a SurfaceView's, a
//   PRIVATE ImageReader's), or queued into an ImageReader as YUV_420_888 or
//   as a JPEG encoded by the host (ADR 0278). A frame is cropped to the
//   output's aspect ratio around its centre and scaled to the output's
//   size, as the camera service does for a stream of another aspect ratio
//   than the sensor's.

#include <errno.h>
#include <jni.h>
#include <nativehelper/JNIHelp.h>
#include <string.h>

#include <algorithm>
#include <vector>

#include "../graphics/include/andruna/gralloc.h"
#include "andruna_jni.h"
#include "camera_common.h"
#include "pictures.h"

#undef LOG_TAG
#define LOG_TAG "AndrunaCamera2"

using namespace andruna_camera;

namespace {

// ---- SurfaceUtils ----------------------------------------------------------

constexpr int BAD_VALUE = -22;  // android::BAD_VALUE

// The window of a Surface for a query, or null with BAD_VALUE semantics.
struct WindowRef {
    ANativeWindow* w;
    WindowRef(JNIEnv* env, jobject surface) : w(surfaceWindow(env, surface)) {}
    ~WindowRef() { releaseWindow(w); }
};

int queryInt(ANativeWindow* w, int what, int* value) {
    return w->query(w, what, value);
}

jint detectSurfaceType(JNIEnv* env, jclass, jobject surface) {
    WindowRef r(env, surface);
    int v = 0;
    if (r.w == nullptr || queryInt(r.w, NATIVE_WINDOW_FORMAT, &v) != 0) return BAD_VALUE;
    return v;
}

jint detectSurfaceDataspace(JNIEnv* env, jclass, jobject surface) {
    WindowRef r(env, surface);
    int v = 0;
    if (r.w == nullptr || queryInt(r.w, NATIVE_WINDOW_FORMAT, &v) != 0) return BAD_VALUE;
    // A window that does not report its dataspace (the compositor's):
    // HAL_DATASPACE_UNKNOWN.
    if (queryInt(r.w, NATIVE_WINDOW_DEFAULT_DATASPACE, &v) != 0) return 0;
    return v;
}

jlong detectSurfaceUsageFlags(JNIEnv* env, jclass, jobject surface) {
    WindowRef r(env, surface);
    if (r.w == nullptr) {
        jniThrowException(env, "java/lang/IllegalArgumentException", "Surface was abandoned");
        return BAD_VALUE;
    }
    uint64_t usage = 0;
    if (r.w->perform(r.w, NATIVE_WINDOW_GET_CONSUMER_USAGE64, &usage) == 0) {
        return static_cast<jlong>(usage);
    }
    int v = 0;
    if (queryInt(r.w, NATIVE_WINDOW_CONSUMER_USAGE_BITS, &v) == 0) {
        return static_cast<jlong>(static_cast<uint32_t>(v));
    }
    // The compositor's windows do not report a consumer usage; their
    // consumer composes (and samples) the buffers, as SurfaceFlinger does.
    if (queryInt(r.w, NATIVE_WINDOW_QUEUES_TO_WINDOW_COMPOSER, &v) == 0 && v == 1) {
        constexpr uint64_t kGpuSampledImage = 1ull << 8, kComposerOverlay = 1ull << 11;
        return static_cast<jlong>(kGpuSampledImage | kComposerOverlay);
    }
    return 0;
}

jint detectSurfaceDimens(JNIEnv* env, jclass, jobject surface, jintArray dimens) {
    if (dimens == nullptr || env->GetArrayLength(dimens) < 2) {
        jniThrowNullPointerException(env, "dimens");
        return BAD_VALUE;
    }
    WindowRef r(env, surface);
    int d[2] = {0, 0};
    if (r.w == nullptr || queryInt(r.w, NATIVE_WINDOW_WIDTH, &d[0]) != 0 ||
        queryInt(r.w, NATIVE_WINDOW_HEIGHT, &d[1]) != 0) {
        return BAD_VALUE;
    }
    env->SetIntArrayRegion(dimens, 0, 2, d);
    return 0;
}

jlong surfaceId(JNIEnv* env, jclass, jobject surface) {
    WindowRef r(env, surface);
    if (r.w == nullptr) {
        jniThrowException(env, "java/lang/IllegalArgumentException", "Surface was abandoned");
        return 0;
    }
    return reinterpret_cast<jlong>(r.w);
}

const JNINativeMethod kSurfaceUtils[] = {
        {"nativeDetectSurfaceType", "(Landroid/view/Surface;)I",
         reinterpret_cast<void*>(detectSurfaceType)},
        {"nativeDetectSurfaceDataspace", "(Landroid/view/Surface;)I",
         reinterpret_cast<void*>(detectSurfaceDataspace)},
        {"nativeDetectSurfaceUsageFlags", "(Landroid/view/Surface;)J",
         reinterpret_cast<void*>(detectSurfaceUsageFlags)},
        {"nativeDetectSurfaceDimens", "(Landroid/view/Surface;[I)I",
         reinterpret_cast<void*>(detectSurfaceDimens)},
        {"nativeGetSurfaceId", "(Landroid/view/Surface;)J", reinterpret_cast<void*>(surfaceId)},
        {"nativeGetSurfaceUniqueId", "(Landroid/view/Surface;)J",
         reinterpret_cast<void*>(surfaceId)},
};

// ---- the camera's host functions ------------------------------------------

const Camera* cameraAt(jint index) {
    const auto& list = cameras();
    if (index < 0 || static_cast<size_t>(index) >= list.size()) return nullptr;
    return &list[index];
}

jint cameraCount(JNIEnv*, jclass) {
    return static_cast<jint>(cameras().size());
}

// {id, facing, device, autofocus} of camera `index`.
jintArray cameraInfo(JNIEnv* env, jclass, jint index) {
    const Camera* c = cameraAt(index);
    if (c == nullptr) return nullptr;
    const bool focuses = c->info.autofocus != 0 && andruna_camera_focus != nullptr;
    jint v[4] = {static_cast<jint>(c->info.id), static_cast<jint>(c->info.facing),
                 static_cast<jint>(c->info.device), focuses ? 1 : 0};
    jintArray a = env->NewIntArray(4);
    if (a != nullptr) env->SetIntArrayRegion(a, 0, 4, v);
    return a;
}

jstring cameraName(JNIEnv* env, jclass, jint index) {
    const Camera* c = cameraAt(index);
    return c == nullptr ? nullptr : env->NewStringUTF(c->info.name);
}

// {width, height, maxFps, minFps} per mode, largest first.
jintArray cameraModes(JNIEnv* env, jclass, jint index) {
    const Camera* c = cameraAt(index);
    if (c == nullptr) return nullptr;
    std::vector<jint> v;
    for (const auto& m : c->modes) {
        v.push_back(static_cast<jint>(m.width));
        v.push_back(static_cast<jint>(m.height));
        v.push_back(static_cast<jint>(m.max_fps));
        v.push_back(static_cast<jint>(m.min_fps));
    }
    jintArray a = env->NewIntArray(static_cast<jsize>(v.size()));
    if (a != nullptr) env->SetIntArrayRegion(a, 0, static_cast<jsize>(v.size()), v.data());
    return a;
}

// Opens camera `id` at w x h (rate up to fps): 0 with handle[0] and the
// mode it opened at in mode[0..2], or a negative errno.
jint openCamera(JNIEnv* env, jclass, jint id, jint w, jint h, jint fps, jlongArray handle,
                jintArray mode) {
    if (!andruna_camera_available()) return -ENODEV;
    andruna_camera_mode want = {static_cast<uint32_t>(w), static_cast<uint32_t>(h),
                                static_cast<uint32_t>(fps), 0};
    andruna_camera_mode got = {};
    uint64_t hd = 0;
    int r = andruna_camera_open(static_cast<uint32_t>(id), &want, &got, &hd);
    if (r != 0) return r;
    jlong hv = static_cast<jlong>(hd);
    env->SetLongArrayRegion(handle, 0, 1, &hv);
    jint m[3] = {static_cast<jint>(got.width), static_cast<jint>(got.height),
                 static_cast<jint>(got.max_fps)};
    env->SetIntArrayRegion(mode, 0, 3, m);
    return 0;
}

jint startCamera(JNIEnv*, jclass, jlong handle) {
    return andruna_camera_start(static_cast<uint64_t>(handle));
}

jint stopCamera(JNIEnv*, jclass, jlong handle) {
    return andruna_camera_stop(static_cast<uint64_t>(handle));
}

jint focusCamera(JNIEnv*, jclass, jlong handle, jint op, jint number) {
    if (andruna_camera_focus == nullptr) return -EOPNOTSUPP;
    return andruna_camera_focus(static_cast<uint64_t>(handle), static_cast<uint32_t>(op),
                                static_cast<uint32_t>(number));
}

jint closeCamera(JNIEnv*, jclass, jlong handle) {
    return andruna_camera_close(static_cast<uint64_t>(handle));
}

// ---- frames -----------------------------------------------------------------

struct Frame {
    std::vector<uint8_t> nv12;
    int width = 0;
    int height = 0;
    int64_t timestamp = 0;
    uint64_t sequence = 0;
    uint32_t focus = 0;
};

jlong newFrame(JNIEnv*, jclass) {
    return reinterpret_cast<jlong>(new Frame());
}

void freeFrame(JNIEnv*, jclass, jlong frame) {
    delete reinterpret_cast<Frame*>(frame);
}

// The next frame of the open camera into `frame` (w x h: the open size):
// 0, -ETIMEDOUT, -ENODEV (the camera went away), -EINVAL (stopped).
jint nextFrame(JNIEnv*, jclass, jlong handle, jlong frame, jint w, jint h, jlong timeoutNs) {
    auto* f = reinterpret_cast<Frame*>(frame);
    f->nv12.resize(static_cast<size_t>(w) * h * 3 / 2);
    struct andruna_camera_frame info = {};
    int64_t n = andruna_camera_frame(static_cast<uint64_t>(handle), f->nv12.data(), f->nv12.size(),
                                     timeoutNs, &info);
    if (n < 0) return static_cast<jint>(n);
    f->width = static_cast<int>(info.width);
    f->height = static_cast<int>(info.height);
    f->timestamp = info.time_ns;
    f->sequence = info.sequence;
    f->focus = info.focus;
    return 0;
}

jlong frameTimestamp(JNIEnv*, jclass, jlong frame) {
    return reinterpret_cast<Frame*>(frame)->timestamp;
}

jint frameFocus(JNIEnv*, jclass, jlong frame) {
    return static_cast<jint>(reinterpret_cast<Frame*>(frame)->focus);
}

// The frame cropped to dw:dh around its centre and scaled (nearest) to
// dw x dh (even sizes), into `out`.
void cropScale(const Frame& f, int dw, int dh, std::vector<uint8_t>* out) {
    const int sw = f.width, sh = f.height;
    out->resize(static_cast<size_t>(dw) * dh * 3 / 2);
    if (sw == dw && sh == dh) {
        memcpy(out->data(), f.nv12.data(), out->size());
        return;
    }
    int cw = sw, ch = sh;
    if (static_cast<int64_t>(sw) * dh > static_cast<int64_t>(dw) * sh) {
        cw = static_cast<int>(static_cast<int64_t>(sh) * dw / dh);
    } else {
        ch = static_cast<int>(static_cast<int64_t>(sw) * dh / dw);
    }
    cw &= ~1;
    ch &= ~1;
    const int cx = ((sw - cw) / 2) & ~1, cy = ((sh - ch) / 2) & ~1;
    const uint8_t* sy = f.nv12.data();
    const uint8_t* suv = sy + static_cast<size_t>(sw) * sh;
    uint8_t* dy = out->data();
    uint8_t* duv = dy + static_cast<size_t>(dw) * dh;
    std::vector<int> cols(dw);
    for (int x = 0; x < dw; x++) cols[x] = cx + static_cast<int>(static_cast<int64_t>(x) * cw / dw);
    for (int y = 0; y < dh; y++) {
        const int syy = cy + static_cast<int>(static_cast<int64_t>(y) * ch / dh);
        const uint8_t* row = sy + static_cast<size_t>(syy) * sw;
        uint8_t* d = dy + static_cast<size_t>(y) * dw;
        for (int x = 0; x < dw; x++) d[x] = row[cols[x]];
    }
    for (int y = 0; y < dh / 2; y++) {
        const int syy = (cy + static_cast<int>(static_cast<int64_t>(y * 2) * ch / dh)) / 2;
        const uint8_t* row = suv + static_cast<size_t>(syy) * sw;
        uint8_t* d = duv + static_cast<size_t>(y) * dw;
        for (int x = 0; x < dw / 2; x++) {
            const int sx = cols[x * 2] & ~1;
            d[2 * x] = row[sx];
            d[2 * x + 1] = row[sx + 1];
        }
    }
}

// ---- outputs -----------------------------------------------------------------

constexpr int KIND_WINDOW = 0;
constexpr int KIND_YUV = 1;
constexpr int KIND_JPEG = 2;

// How long a JPEG picture waits for a buffer of its reader. Frames of a
// stream do not wait.
constexpr int64_t JPEG_WAIT_NS = 1000000000;

struct Output {
    ANativeWindow* window = nullptr;
    // The producer of a YUV or JPEG reader, connected with its first frame:
    // an app may ask about outputs that a session is using.
    andruna_pictures* pictures = nullptr;
    int kind = KIND_WINDOW;
    // The window is drawn into: a window, or a reader without such pictures.
    bool drawn = false;
    // It was, so this output is its producer.
    bool drew = false;
    int width = 0;
    int height = 0;
    std::vector<uint8_t> scaled;
    std::vector<uint8_t> jpeg;
};

// The output of `surface`: kind, width, height, HAL format in info; 0 when the
// Surface has no window (abandoned).
jlong openOutput(JNIEnv* env, jclass, jobject surface, jintArray info) {
    ANativeWindow* w = surfaceWindow(env, surface);
    if (w == nullptr) return 0;
    auto* o = new Output();
    o->window = w;
    const andruna_picture_functions* api = pictureFunctions();
    int format = api != nullptr ? api->format(w) : 0;
    o->drawn = format == 0;
    if (o->drawn) w->query(w, NATIVE_WINDOW_FORMAT, &format);
    // Only image readers ask for their rows from the top.
    uint64_t usage = 0;
    w->perform(w, NATIVE_WINDOW_GET_CONSUMER_USAGE64, &usage);
    if (format == HAL_PIXEL_FORMAT_BLOB) {
        o->kind = KIND_JPEG;
    } else if (!o->drawn || (usage & ANDRUNA_GRALLOC_USAGE_TOP_DOWN) != 0) {
        o->kind = KIND_YUV;
    }
    // A Surface has no default size before its first producer connects; its
    // queue has a reader's from the start.
    const bool reader = o->kind != KIND_WINDOW;
    w->query(w, reader ? NATIVE_WINDOW_WIDTH : NATIVE_WINDOW_DEFAULT_WIDTH, &o->width);
    w->query(w, reader ? NATIVE_WINDOW_HEIGHT : NATIVE_WINDOW_DEFAULT_HEIGHT, &o->height);
    jint v[4] = {o->kind, o->width, o->height, format};
    env->SetIntArrayRegion(info, 0, 4, v);
    return reinterpret_cast<jlong>(o);
}

void releaseOutput(JNIEnv*, jclass, jlong output) {
    auto* o = reinterpret_cast<Output*>(output);
    if (o == nullptr) return;
    const andruna_picture_functions* api = pictureFunctions();
    if (api != nullptr) {
        api->disconnect(o->pictures);
        if (o->drew) api->drawing_done(o->window);
    }
    releaseWindow(o->window);
    delete o;
}

// Draws `frame` into the output's window at `w` x `h` pixels.
jint draw(Output* o, const Frame& frame, int w, int h) {
    if (const andruna_picture_functions* api = pictureFunctions()) {
        api->drawing_time(o->window, frame.timestamp);
    }
    cropScale(frame, w & ~1, h & ~1, &o->scaled);
    o->drew = true;
    return drawFrame(o->window, o->scaled.data(), w & ~1, h & ~1, 0, false) ? 0 : -EIO;
}

// Delivers `frame` to `output`: 0; -ENOBUFS (the consumer holds every
// image, the frame is dropped); -ENODEV (abandoned); -EIO (not drawn or
// not encoded).
jint deliver(JNIEnv*, jclass, jlong frame, jlong output, jint jpegQuality,
             jint jpegOrientation) {
    auto* f = reinterpret_cast<Frame*>(frame);
    auto* o = reinterpret_cast<Output*>(output);
    if (f == nullptr || o == nullptr || f->width <= 0) return -EINVAL;
    if (o->kind == KIND_WINDOW) {
        // The window's current default size (a TextureView may resize it).
        int w = o->width, h = o->height;
        o->window->query(o->window, NATIVE_WINDOW_DEFAULT_WIDTH, &w);
        o->window->query(o->window, NATIVE_WINDOW_DEFAULT_HEIGHT, &h);
        if (w < 2 || h < 2) {
            w = f->width;
            h = f->height;
        }
        return draw(o, *f, w, h);
    }
    if (o->drawn) return draw(o, *f, o->width, o->height);
    const andruna_picture_functions* api = pictureFunctions();
    if (o->pictures == nullptr) {
        o->pictures = api->connect(o->window, NATIVE_WINDOW_API_CAMERA);
        if (o->pictures == nullptr) return -ENODEV;
    }
    const int w = o->width & ~1, h = o->height & ~1;
    cropScale(*f, w, h, &o->scaled);
    if (o->kind == KIND_YUV) {
        const andruna_nv12_picture picture = {
                o->scaled.data(), o->scaled.data() + static_cast<size_t>(w) * h, w, w, h};
        return api->post_nv12(o->pictures, &picture, f->timestamp, 0);
    }
    o->jpeg.resize(o->scaled.size() + (1 << 16));
    int64_t n = andruna_camera_jpeg(o->scaled.data(), static_cast<uint32_t>(w),
                                    static_cast<uint32_t>(h),
                                    static_cast<uint32_t>(std::clamp(jpegQuality, 1, 100)),
                                    o->jpeg.data(), o->jpeg.size());
    if (n <= 0) return -EIO;
    const size_t size = setJpegRotation(&o->jpeg, static_cast<size_t>(n), jpegOrientation);
    return api->post_bytes(o->pictures, o->jpeg.data(), size, f->timestamp, JPEG_WAIT_NS);
}

const JNINativeMethod kNative[] = {
        {"nativeCameraCount", "()I", reinterpret_cast<void*>(cameraCount)},
        {"nativeCameraInfo", "(I)[I", reinterpret_cast<void*>(cameraInfo)},
        {"nativeCameraName", "(I)Ljava/lang/String;", reinterpret_cast<void*>(cameraName)},
        {"nativeCameraModes", "(I)[I", reinterpret_cast<void*>(cameraModes)},
        {"nativeOpen", "(IIII[J[I)I", reinterpret_cast<void*>(openCamera)},
        {"nativeStart", "(J)I", reinterpret_cast<void*>(startCamera)},
        {"nativeStop", "(J)I", reinterpret_cast<void*>(stopCamera)},
        {"nativeFocus", "(JII)I", reinterpret_cast<void*>(focusCamera)},
        {"nativeClose", "(J)I", reinterpret_cast<void*>(closeCamera)},
        {"nativeNewFrame", "()J", reinterpret_cast<void*>(newFrame)},
        {"nativeFreeFrame", "(J)V", reinterpret_cast<void*>(freeFrame)},
        {"nativeNextFrame", "(JJIIJ)I", reinterpret_cast<void*>(nextFrame)},
        {"nativeFrameTimestamp", "(J)J", reinterpret_cast<void*>(frameTimestamp)},
        {"nativeFrameFocus", "(J)I", reinterpret_cast<void*>(frameFocus)},
        {"nativeOpenOutput", "(Landroid/view/Surface;[I)J", reinterpret_cast<void*>(openOutput)},
        {"nativeReleaseOutput", "(J)V", reinterpret_cast<void*>(releaseOutput)},
        {"nativeDeliver", "(JJII)I", reinterpret_cast<void*>(deliver)},
};

}  // namespace

int register_andruna_camera2(JNIEnv* env) {
    andrunaRegisterNatives(env, "android/hardware/camera2/utils/SurfaceUtils", kSurfaceUtils,
                           sizeof(kSurfaceUtils) / sizeof(kSurfaceUtils[0]));
    andrunaRegisterNatives(env, "android/hardware/camera2/impl/AndrunaCameraNative", kNative,
                           sizeof(kNative) / sizeof(kNative[0]));
    return 0;
}
