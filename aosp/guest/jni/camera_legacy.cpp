// Andruna: android.hardware.Camera's natives on the PC's cameras (ADR 0151).
//
// AOSP's android_hardware_Camera.cpp talks to the camera service through
// libcamera_client; Andruna has no camera service. These natives open the
// camera through the host (sysd captures it after the CAMERA check) and do
// what the camera service and its legacy HAL do for the app:
//
// - cameras: the back and front cameras the host lists (a PC camera is
//   both, per the compatibility policy); external cameras are left out, as
//   the legacy API does. Orientation 0: Windows delivers upright frames.
// - parameters: the sizes and frame rates Media Foundation reports; the
//   focus modes auto and continuous for a camera whose lens Windows can
//   move (ADR 0253), else fixed; no focus areas, no flash, no zoom, no exposure compensation, no face detection;
//   the focal length and view angles are typical webcam values (Windows
//   does not report the optics).
// - preview: frames drawn into the preview Surface or SurfaceTexture
//   (scaled to its buffers, rotated by setDisplayOrientation, mirrored for
//   a front camera as the camera service does); preview callbacks in NV21
//   or YV12, with or without callback buffers.
// - takePicture: the next frame at the picture size, encoded as JPEG by
//   the host; the preview stops, as on Android. The host is told it is a
//   picture (andruna_camera_picture): with an image in place of the
//   camera, each picture after the first asks for a new image.
// - autoFocus: the lens focuses and stays there, and the callback says
//   whether it came to rest; with fixed focus, success with the next frame
//   (as the class documents). A picture of another size than the preview's
//   opens the camera anew, so it focuses before it is taken.

#include <errno.h>
#include <jni.h>
#include <nativehelper/JNIHelp.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <algorithm>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <deque>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include "andruna_camera_record.h"
#include "andruna_jni.h"
#include "camera_common.h"
#include "native_held.h"

#undef LOG_TAG
#define LOG_TAG "AndrunaCamera"
#define LOGW(...) __android_log_print(ANDROID_LOG_WARN, LOG_TAG, __VA_ARGS__)

using namespace andruna_camera;

namespace {

// android.hardware.Camera's message types.
constexpr int MSG_ERROR = 0x001;
constexpr int MSG_SHUTTER = 0x002;
constexpr int MSG_FOCUS = 0x004;
constexpr int MSG_PREVIEW_FRAME = 0x010;
constexpr int MSG_RAW_IMAGE = 0x080;
constexpr int MSG_COMPRESSED_IMAGE = 0x100;
constexpr int MSG_RAW_IMAGE_NOTIFY = 0x200;
// CAMERA_ERROR_SERVER_DIED-like: the device went away.
constexpr int ERROR_EVICTED = 2;

struct Fields {
    jfieldID context;
    jfieldID facing;
    jfieldID orientation;
    jfieldID canDisableShutterSound;
    jmethodID postEvent;
    jclass camera;
} gFields;

// The cameras the legacy API sees: back and front.
std::vector<const Camera*> legacyCameras() {
    std::vector<const Camera*> v;
    for (const Camera& c : cameras()) {
        if (c.info.facing != ANDRUNA_CAMERA_FACING_EXTERNAL) v.push_back(&c);
    }
    return v;
}

using Params = std::map<std::string, std::string>;

std::string flatten(const Params& p) {
    std::string s;
    for (const auto& [k, v] : p) {
        if (!s.empty()) s += ';';
        s += k + '=' + v;
    }
    return s;
}

Params unflatten(const std::string& s) {
    Params p;
    size_t at = 0;
    while (at < s.size()) {
        size_t end = s.find(';', at);
        if (end == std::string::npos) end = s.size();
        std::string kv = s.substr(at, end - at);
        size_t eq = kv.find('=');
        if (eq != std::string::npos) p[kv.substr(0, eq)] = kv.substr(eq + 1);
        at = end + 1;
    }
    return p;
}

bool parseSize(const std::string& s, int* w, int* h) {
    return sscanf(s.c_str(), "%dx%d", w, h) == 2 && *w > 0 && *h > 0;
}

std::string sizeStr(int w, int h) {
    return std::to_string(w) + "x" + std::to_string(h);
}

struct Context {
    ~Context();

    // Held while the preview or a recording starts or stops and while the
    // camera is released: a MediaRecorder does the former on a thread of
    // its own. Taken before the other locks, by none of the threads below.
    std::mutex control;
    const Camera* camera = nullptr;
    jobject weakThis = nullptr;  // global ref of the WeakReference Java passes
    std::mutex lock;
    Params params;
    uint64_t handle = 0;
    andruna_camera_mode open = {};  // the size the camera is open at
    ANativeWindow* window = nullptr;
    jobject textureSurface = nullptr;  // global ref, for setPreviewTexture
    int displayOrientation = 0;
    bool previewCallback = false;
    bool manualBuffers = false;
    std::deque<jbyteArray> buffers;  // global refs
    std::thread thread;
    // The preview window is drawn on its own thread with the newest frame,
    // so a window whose consumer stops taking buffers (a SurfaceTexture
    // nobody updates) delays neither the callbacks nor the next frames.
    std::thread drawThread;
    std::mutex drawLock;
    std::condition_variable drawWake;
    std::vector<uint8_t> drawBuf;
    int drawWidth = 0, drawHeight = 0;
    bool drawPending = false;
    // MediaRecorder's window, on a thread of its own as well: a busy
    // encoder delays no preview (ADR 0259).
    std::thread recordThread;
    std::mutex recordLock;
    std::condition_variable recordWake;
    ANativeWindow* recordWindow = nullptr;
    int recordWidth = 0, recordHeight = 0;
    std::vector<uint8_t> recordBuf;
    int recordFrameWidth = 0, recordFrameHeight = 0;
    bool recordPending = false;
    std::atomic<bool> running{false};
    std::atomic<bool> previewing{false};
    std::atomic<bool> released{false};
    // autoFocus: the request's number, whether its callback is due, and
    // since when. The preview thread sends the callback.
    uint32_t focusNumber = 0;
    bool focusWaits = false;
    bool focusFixed = false;
    std::chrono::steady_clock::time_point focusSince;
};

// Asks the open camera to focus (the lock is held); returns the request's
// number, or 0 for fixed focus.
uint32_t focusLocked(Context* c, uint32_t op) {
    if (c->camera->info.autofocus == 0 || andruna_camera_focus == nullptr || c->handle == 0) {
        return 0;
    }
    c->focusNumber = c->focusNumber % 255 + 1;
    return andruna_camera_focus(c->handle, op, c->focusNumber) == 0 ? c->focusNumber : 0;
}

// How the request `number` stands in a frame: 1 in focus, 0 not in focus,
// -1 not known yet.
int focusOutcome(const struct andruna_camera_frame& info, uint32_t number) {
    if (info.focus >> 8 != number) return -1;
    switch (info.focus & 0xff) {
        case ANDRUNA_FOCUS_FOCUSED: return 1;
        case ANDRUNA_FOCUS_NOT_FOCUSED: return 0;
        default: return -1;
    }
}

// The longest a scan may take, longer than the host's own limit.
constexpr auto kFocusLimit = std::chrono::seconds(5);

// A recorder or a picture being taken may still use a camera that is
// released.
andruna::Held<Context> context(JNIEnv* env, jobject thiz) {
    return andruna::heldOf<Context>(env, thiz, gFields.context);
}

Context::~Context() {
    JNIEnv* env = threadEnv();
    if (env == nullptr) return;
    for (jbyteArray b : buffers) env->DeleteGlobalRef(b);
    if (weakThis != nullptr) env->DeleteGlobalRef(weakThis);
    // Set after the release, by a thread that had the camera before it.
    if (textureSurface != nullptr) env->DeleteGlobalRef(textureSurface);
    if (window != nullptr) releaseWindow(window);
}

void post(Context* c, int what, int arg1, int arg2, jobject obj) {
    JNIEnv* env = threadEnv();
    if (env == nullptr || c->weakThis == nullptr || c->released.load()) return;
    env->CallStaticVoidMethod(gFields.camera, gFields.postEvent, c->weakThis, what, arg1, arg2,
                              obj);
    if (env->ExceptionCheck()) env->ExceptionClear();
}

Params defaults(const Camera& cam) {
    Params p;
    std::string sizes, fpsValues, ranges;
    int maxFps = 1, minFps = 1000;
    std::vector<int> rates;
    for (const auto& m : cam.modes) {
        if (!sizes.empty()) sizes += ',';
        sizes += sizeStr(static_cast<int>(m.width), static_cast<int>(m.height));
        maxFps = std::max<int>(maxFps, m.max_fps);
        minFps = std::min<int>(minFps, m.min_fps);
        for (int f : {static_cast<int>(m.min_fps), static_cast<int>(m.max_fps)}) {
            if (std::find(rates.begin(), rates.end(), f) == rates.end()) rates.push_back(f);
        }
    }
    std::sort(rates.begin(), rates.end());
    for (int f : rates) {
        if (!fpsValues.empty()) fpsValues += ',';
        fpsValues += std::to_string(f);
        if (!ranges.empty()) ranges += ',';
        ranges += "(" + std::to_string(f * 1000) + "," + std::to_string(f * 1000) + ")";
    }
    if (minFps < maxFps) {
        ranges += ",(" + std::to_string(minFps * 1000) + "," + std::to_string(maxFps * 1000) + ")";
    }
    // The preview: the largest size up to 1280x720 at the best rate.
    const andruna_camera_mode* preview = &cam.modes.front();
    for (const auto& m : cam.modes) {
        if (m.width <= 1280 && m.height <= 720) {
            preview = &m;
            break;
        }
    }
    const andruna_camera_mode& largest = cam.modes.front();
    p["preview-size"] = sizeStr(preview->width, preview->height);
    p["preview-size-values"] = sizes;
    p["preferred-preview-size-for-video"] = sizeStr(preview->width, preview->height);
    p["preview-format"] = "yuv420sp";
    p["preview-format-values"] = "yuv420sp,yuv420p";
    p["preview-frame-rate"] = std::to_string(preview->max_fps);
    p["preview-frame-rate-values"] = fpsValues;
    p["preview-fps-range"] = std::to_string(minFps * 1000) + "," + std::to_string(maxFps * 1000);
    p["preview-fps-range-values"] = ranges;
    p["picture-size"] = sizeStr(largest.width, largest.height);
    p["picture-size-values"] = sizes;
    p["picture-format"] = "jpeg";
    p["picture-format-values"] = "jpeg";
    p["jpeg-quality"] = "90";
    p["jpeg-thumbnail-width"] = "0";
    p["jpeg-thumbnail-height"] = "0";
    p["jpeg-thumbnail-size-values"] = "0x0";
    p["jpeg-thumbnail-quality"] = "90";
    const bool focuses = cam.info.autofocus != 0;
    p["focus-mode"] = focuses ? "auto" : "fixed";
    p["focus-mode-values"] = focuses ? "auto,continuous-picture,continuous-video" : "fixed";
    p["focus-distances"] = "Infinity,Infinity,Infinity";
    p["whitebalance"] = "auto";
    p["whitebalance-values"] = "auto";
    p["effect"] = "none";
    p["effect-values"] = "none";
    p["antibanding"] = "auto";
    p["antibanding-values"] = "auto";
    p["scene-mode"] = "auto";
    p["scene-mode-values"] = "auto";
    p["exposure-compensation"] = "0";
    p["max-exposure-compensation"] = "0";
    p["min-exposure-compensation"] = "0";
    p["exposure-compensation-step"] = "0";
    p["auto-exposure-lock-supported"] = "false";
    p["auto-whitebalance-lock-supported"] = "false";
    p["zoom-supported"] = "false";
    p["smooth-zoom-supported"] = "false";
    p["video-stabilization-supported"] = "false";
    p["video-snapshot-supported"] = "false";
    p["max-num-focus-areas"] = "0";
    p["max-num-metering-areas"] = "0";
    p["max-num-detected-faces-hw"] = "0";
    p["max-num-detected-faces-sw"] = "0";
    // Typical webcam optics (Windows does not report them).
    p["focal-length"] = "3.0";
    p["horizontal-view-angle"] = "60.0";
    const double vertical =
            60.0 * static_cast<double>(largest.height) / static_cast<double>(largest.width);
    char buf[32];
    snprintf(buf, sizeof(buf), "%.1f", vertical);
    p["vertical-view-angle"] = buf;
    return p;
}

bool hasSize(const Camera& cam, int w, int h) {
    for (const auto& m : cam.modes) {
        if (static_cast<int>(m.width) == w && static_cast<int>(m.height) == h) return true;
    }
    return false;
}

// Opens the camera at w x h, closing it first when it is open at another
// size. Returns 0 or a negative errno.
int openAt(Context* c, int w, int h) {
    if (c->released.load()) return -ENODEV;
    if (c->handle != 0 && static_cast<int>(c->open.width) == w &&
        static_cast<int>(c->open.height) == h) {
        return 0;
    }
    if (c->handle != 0) {
        andruna_camera_close(c->handle);
        c->handle = 0;
    }
    int maxFps = 30;
    int lo = 0, hi = 0;
    if (sscanf(c->params["preview-fps-range"].c_str(), "%d,%d", &lo, &hi) == 2 && hi > 0) {
        maxFps = hi / 1000;
    }
    andruna_camera_mode want = {static_cast<uint32_t>(w), static_cast<uint32_t>(h),
                                static_cast<uint32_t>(maxFps), 0};
    andruna_camera_mode got = {};
    uint64_t h2 = 0;
    int r = andruna_camera_open(c->camera->info.id, &want, &got, &h2);
    if (r == 0) {
        c->handle = h2;
        c->open = got;
    }
    return r;
}

jbyteArray previewBytes(JNIEnv* env, Context* c, const uint8_t* nv12, int w, int h) {
    const bool yv12 = c->params["preview-format"] == "yuv420p";
    const size_t size = yv12 ? yv12Size(w, h) : static_cast<size_t>(w) * h * 3 / 2;
    jbyteArray arr = nullptr;
    if (c->manualBuffers) {
        while (!c->buffers.empty()) {
            jbyteArray b = c->buffers.front();
            c->buffers.pop_front();
            if (static_cast<size_t>(env->GetArrayLength(b)) >= size) {
                arr = static_cast<jbyteArray>(env->NewLocalRef(b));
                env->DeleteGlobalRef(b);
                break;
            }
            // Too small: dropped, as the camera service does.
            env->DeleteGlobalRef(b);
        }
        if (arr == nullptr) return nullptr;
    } else {
        arr = env->NewByteArray(static_cast<jsize>(size));
        if (arr == nullptr) {
            env->ExceptionClear();
            return nullptr;
        }
    }
    jbyte* p = env->GetByteArrayElements(arr, nullptr);
    if (p == nullptr) return nullptr;
    if (yv12) {
        nv12ToYv12(nv12, w, h, reinterpret_cast<uint8_t*>(p));
    } else {
        nv12ToNv21(nv12, w, h, reinterpret_cast<uint8_t*>(p));
    }
    env->ReleaseByteArrayElements(arr, p, 0);
    return arr;
}

void previewLoop(Context* c) {
    JNIEnv* env = threadEnv();
    std::vector<uint8_t> frame;
    while (c->running.load()) {
        uint64_t handle;
        int w, h;
        {
            std::lock_guard<std::mutex> g(c->lock);
            handle = c->handle;
            w = static_cast<int>(c->open.width);
            h = static_cast<int>(c->open.height);
        }
        frame.resize(static_cast<size_t>(w) * h * 3 / 2);
        struct andruna_camera_frame info = {};
        int64_t n = andruna_camera_frame(handle, frame.data(), frame.size(), 200000000LL, &info);
        int focused = -1;
        {
            std::lock_guard<std::mutex> g(c->lock);
            if (c->focusWaits) {
                if (c->focusFixed) {
                    focused = 1;
                } else if (n >= 0) {
                    focused = focusOutcome(info, c->focusNumber);
                }
                if (focused < 0 && std::chrono::steady_clock::now() - c->focusSince > kFocusLimit) {
                    focused = 0;
                }
                if (focused >= 0) c->focusWaits = false;
            }
        }
        if (focused >= 0) post(c, MSG_FOCUS, focused, 0, nullptr);
        if (n == -ETIMEDOUT) continue;
        if (n < 0) {
            if (n == -ENODEV && c->running.load()) {
                post(c, MSG_ERROR, ERROR_EVICTED, 0, nullptr);
            }
            break;
        }
        {
            std::lock_guard<std::mutex> d(c->recordLock);
            if (c->recordWindow != nullptr) {
                c->recordBuf.assign(frame.begin(), frame.begin() + n);
                c->recordFrameWidth = static_cast<int>(info.width);
                c->recordFrameHeight = static_cast<int>(info.height);
                c->recordPending = true;
                c->recordWake.notify_one();
            }
        }
        std::lock_guard<std::mutex> g(c->lock);
        if (c->window != nullptr) {
            std::lock_guard<std::mutex> d(c->drawLock);
            c->drawBuf.assign(frame.begin(), frame.begin() + n);
            c->drawWidth = static_cast<int>(info.width);
            c->drawHeight = static_cast<int>(info.height);
            c->drawPending = true;
            c->drawWake.notify_one();
        }
        if (c->previewCallback && env != nullptr) {
            jbyteArray arr = previewBytes(env, c, frame.data(), static_cast<int>(info.width),
                                          static_cast<int>(info.height));
            if (arr != nullptr) {
                post(c, MSG_PREVIEW_FRAME, 0, 0, arr);
                env->DeleteLocalRef(arr);
            }
        }
    }
}

void drawLoop(Context* c) {
    std::vector<uint8_t> frame;
    while (true) {
        int w, h;
        {
            std::unique_lock<std::mutex> d(c->drawLock);
            c->drawWake.wait(d, [c] { return c->drawPending || !c->running.load(); });
            if (!c->running.load()) break;
            frame.swap(c->drawBuf);
            w = c->drawWidth;
            h = c->drawHeight;
            c->drawPending = false;
        }
        ANativeWindow* window;
        int orientation;
        {
            std::lock_guard<std::mutex> g(c->lock);
            window = c->window;
            orientation = c->displayOrientation;
            if (window != nullptr) window->common.incRef(&window->common);
        }
        if (window == nullptr) continue;
        drawFrame(window, frame.data(), w, h, orientation,
                  c->camera->info.facing == ANDRUNA_CAMERA_FACING_FRONT);
        releaseWindow(window);
    }
}

// The middle of an NV12 frame in the shape of width x height.
void cropTo(std::vector<uint8_t>* frame, int* w, int* h, int width, int height) {
    int cw = *w, ch = *h;
    if (static_cast<int64_t>(cw) * height > static_cast<int64_t>(ch) * width) {
        cw = static_cast<int>(static_cast<int64_t>(ch) * width / height);
    } else {
        ch = static_cast<int>(static_cast<int64_t>(cw) * height / width);
    }
    cw = std::max(2, cw & ~1);
    ch = std::max(2, ch & ~1);
    if (cw == *w && ch == *h) return;
    const int x = (*w - cw) / 2 & ~1, y = (*h - ch) / 2 & ~1;
    std::vector<uint8_t> out(static_cast<size_t>(cw) * ch * 3 / 2);
    const uint8_t* uv = frame->data() + static_cast<size_t>(*w) * *h;
    for (int i = 0; i < ch; i++) {
        memcpy(&out[static_cast<size_t>(i) * cw],
               frame->data() + static_cast<size_t>(y + i) * *w + x, cw);
    }
    for (int i = 0; i < ch / 2; i++) {
        memcpy(&out[static_cast<size_t>(ch + i) * cw], uv + static_cast<size_t>(y / 2 + i) * *w + x,
               cw);
    }
    frame->swap(out);
    *w = cw;
    *h = ch;
}

void recordLoop(Context* c) {
    std::vector<uint8_t> frame;
    for (;;) {
        int w, h, width, height;
        ANativeWindow* window;
        {
            std::unique_lock<std::mutex> d(c->recordLock);
            c->recordWake.wait(d, [c] { return c->recordPending || c->recordWindow == nullptr; });
            if (c->recordWindow == nullptr) return;
            frame.swap(c->recordBuf);
            w = c->recordFrameWidth;
            h = c->recordFrameHeight;
            width = c->recordWidth;
            height = c->recordHeight;
            c->recordPending = false;
            window = c->recordWindow;
            window->common.incRef(&window->common);
        }
        cropTo(&frame, &w, &h, width, height);
        drawFrame(window, frame.data(), w, h, 0, false);
        releaseWindow(window);
    }
}

void stopRecording(Context* c) {
    ANativeWindow* window;
    {
        std::lock_guard<std::mutex> d(c->recordLock);
        window = c->recordWindow;
        c->recordWindow = nullptr;
        c->recordPending = false;
        c->recordWake.notify_all();
    }
    if (c->recordThread.joinable()) c->recordThread.join();
    if (window != nullptr) {
        disconnectWindow(window);
        releaseWindow(window);
    }
}

// Stops the preview threads (the lock is not held).
void stopPreview(Context* c) {
    c->running.store(false);
    {
        std::lock_guard<std::mutex> d(c->drawLock);
        c->drawWake.notify_all();
    }
    if (c->thread.joinable()) c->thread.join();
    if (c->drawThread.joinable()) c->drawThread.join();
    if (c->handle != 0) andruna_camera_stop(c->handle);
    // Without a preview nobody answers an autoFocus any more.
    {
        std::lock_guard<std::mutex> g(c->lock);
        c->focusWaits = false;
    }
    c->previewing.store(false);
}

int startPreview(Context* c) {
    if (c->previewing.load()) return 0;
    int w = 0, h = 0;
    {
        std::lock_guard<std::mutex> g(c->lock);
        if (!parseSize(c->params["preview-size"], &w, &h)) return -EINVAL;
        int r = openAt(c, w, h);
        if (r != 0) return r;
        r = andruna_camera_start(c->handle);
        if (r != 0) return r;
    }
    c->running.store(true);
    c->previewing.store(true);
    c->thread = std::thread(previewLoop, c);
    c->drawThread = std::thread(drawLoop, c);
    return 0;
}

void setWindow(Context* c, ANativeWindow* w, jobject textureSurface, JNIEnv* env) {
    std::lock_guard<std::mutex> g(c->lock);
    if (c->window != nullptr) {
        disconnectWindow(c->window);
        releaseWindow(c->window);
    }
    c->window = w;
    if (c->textureSurface != nullptr) {
        env->DeleteGlobalRef(c->textureSurface);
    }
    c->textureSurface = textureSurface != nullptr ? env->NewGlobalRef(textureSurface) : nullptr;
}

// ---- natives -----------------------------------------------------------

jint getNumberOfCameras(JNIEnv*, jclass, jobject, jint) {
    return static_cast<jint>(legacyCameras().size());
}

void getCameraInfo(JNIEnv* env, jclass, jint id, jobject, jobject, jint, jobject info) {
    auto v = legacyCameras();
    if (id < 0 || static_cast<size_t>(id) >= v.size()) {
        jniThrowRuntimeException(env, "Fail to get camera info");
        return;
    }
    // CameraInfo.CAMERA_FACING_BACK 0, CAMERA_FACING_FRONT 1.
    env->SetIntField(info, gFields.facing,
                     v[id]->info.facing == ANDRUNA_CAMERA_FACING_FRONT ? 1 : 0);
    env->SetIntField(info, gFields.orientation, 0);
    env->SetBooleanField(info, gFields.canDisableShutterSound, JNI_TRUE);
}

jint setup(JNIEnv* env, jobject thiz, jobject weakThis, jint id, jobject, jboolean, jobject,
           jint) {
    auto v = legacyCameras();
    if (id < 0 || static_cast<size_t>(id) >= v.size()) return -ENODEV;
    auto held = std::make_shared<Context>();
    Context* c = held.get();
    c->camera = v[id];
    c->params = defaults(*c->camera);
    int w = 0, h = 0;
    parseSize(c->params["preview-size"], &w, &h);
    // Opening asks sysd, which checks the CAMERA permission (it may ask
    // the user); -EACCES ends in "Fail to connect to camera service".
    int r = openAt(c, w, h);
    if (r != 0) {
        return r == -EACCES ? -EACCES : (r == -EBUSY ? -EBUSY : -ENODEV);
    }
    c->weakThis = env->NewGlobalRef(weakThis);
    andruna::setHeld(env, thiz, gFields.context, std::move(held));
    return 0;
}

void release(JNIEnv* env, jobject thiz) {
    const auto held = andruna::takeHeld<Context>(env, thiz, gFields.context);
    Context* c = held.get();
    if (c == nullptr) return;
    std::lock_guard<std::mutex> control(c->control);
    stopPreview(c);
    stopRecording(c);
    {
        std::lock_guard<std::mutex> g(c->lock);
        c->released.store(true);
        if (c->handle != 0) andruna_camera_close(c->handle);
        c->handle = 0;
    }
    setWindow(c, nullptr, nullptr, env);
}

andruna::Held<Context> live(JNIEnv* env, jobject thiz) {
    auto c = context(env, thiz);
    if (c == nullptr) jniThrowRuntimeException(env, "Camera is being used after Camera.release() was called");
    return c;
}

void setPreviewSurface(JNIEnv* env, jobject thiz, jobject surface) {
    const auto held = live(env, thiz);
    Context* c = held.get();
    if (c == nullptr) return;
    // A Surface without a window (a SurfaceHolder before surfaceCreated or
    // after surfaceDestroyed) is no preview target, not an error: AOSP's
    // android_hardware_Camera_setPreviewSurface passes a null producer on.
    // The preview runs without being drawn until a target is set.
    setWindow(c, surfaceWindow(env, surface), nullptr, env);
}

void setPreviewTexture(JNIEnv* env, jobject thiz, jobject texture) {
    const auto held = live(env, thiz);
    Context* c = held.get();
    if (c == nullptr) return;
    if (texture == nullptr) {
        setWindow(c, nullptr, nullptr, env);
        return;
    }
    jobject s = surfaceOfTexture(env, texture);
    ANativeWindow* w = s != nullptr ? surfaceWindow(env, s) : nullptr;
    if (w == nullptr) {
        if (s != nullptr) env->DeleteLocalRef(s);
        jniThrowException(env, "java/io/IOException", "setPreviewTexture failed");
        return;
    }
    setWindow(c, w, s, env);
    env->DeleteLocalRef(s);
}

void setPreviewCallbackSurface(JNIEnv* env, jobject, jobject) {
    // Preview callbacks into a Surface are not offered (no app was seen to
    // use this hidden method).
    jniThrowRuntimeException(env, "setPreviewCallbackSurface is not supported");
}

void startPreviewNative(JNIEnv* env, jobject thiz) {
    const auto held = live(env, thiz);
    Context* c = held.get();
    if (c == nullptr) return;
    std::lock_guard<std::mutex> control(c->control);
    if (startPreview(c) != 0) jniThrowRuntimeException(env, "startPreview failed");
}

void stopPreviewNative(JNIEnv* env, jobject thiz) {
    const auto held = context(env, thiz);
    Context* c = held.get();
    if (c == nullptr) return;
    std::lock_guard<std::mutex> control(c->control);
    stopPreview(c);
}

jboolean previewEnabled(JNIEnv* env, jobject thiz) {
    const auto held = context(env, thiz);
    Context* c = held.get();
    return c != nullptr && c->previewing.load() ? JNI_TRUE : JNI_FALSE;
}

void setHasPreviewCallback(JNIEnv* env, jobject thiz, jboolean installed, jboolean manual) {
    const auto held = context(env, thiz);
    Context* c = held.get();
    if (c == nullptr) return;
    std::lock_guard<std::mutex> g(c->lock);
    c->previewCallback = installed;
    c->manualBuffers = manual;
    if (!manual) {
        for (jbyteArray b : c->buffers) env->DeleteGlobalRef(b);
        c->buffers.clear();
    }
}

void addCallbackBuffer(JNIEnv* env, jobject thiz, jbyteArray buffer, jint msgType) {
    const auto held = context(env, thiz);
    Context* c = held.get();
    if (c == nullptr || buffer == nullptr) return;
    if (msgType != MSG_PREVIEW_FRAME) return;  // no raw images
    std::lock_guard<std::mutex> g(c->lock);
    c->buffers.push_back(static_cast<jbyteArray>(env->NewGlobalRef(buffer)));
}

void autoFocus(JNIEnv* env, jobject thiz) {
    const auto held = live(env, thiz);
    Context* c = held.get();
    if (c == nullptr) return;
    if (!c->previewing.load()) {
        // As the camera service answers without a preview.
        jniThrowRuntimeException(env, "autoFocus failed");
        return;
    }
    // Fixed focus (also an image in place of the camera): the "fake"
    // callback the class documents, with the next frame.
    std::lock_guard<std::mutex> g(c->lock);
    c->focusFixed = focusLocked(c, ANDRUNA_FOCUS_SCAN) == 0;
    c->focusSince = std::chrono::steady_clock::now();
    c->focusWaits = true;
}

void cancelAutoFocus(JNIEnv* env, jobject thiz) {
    const auto held = context(env, thiz);
    Context* c = held.get();
    if (c == nullptr) return;
    std::lock_guard<std::mutex> g(c->lock);
    c->focusWaits = false;
    if (c->focusNumber != 0) focusLocked(c, ANDRUNA_FOCUS_RUN);
}

void takePicture(JNIEnv* env, jobject thiz, jint msgType) {
    const auto held = live(env, thiz);
    Context* c = held.get();
    if (c == nullptr) return;
    std::lock_guard<std::mutex> control(c->control);
    stopPreview(c);
    int w = 0, h = 0, quality = 90, rotation = 0;
    uint32_t focus = 0;
    uint64_t handle = 0;
    size_t size = 0;
    {
        std::lock_guard<std::mutex> g(c->lock);
        if (!parseSize(c->params["picture-size"], &w, &h)) {
            jniThrowRuntimeException(env, "takePicture failed");
            return;
        }
        quality = atoi(c->params["jpeg-quality"].c_str());
        if (auto r = c->params.find("rotation"); r != c->params.end()) {
            rotation = atoi(r->second.c_str());
        }
        c->focusWaits = false;
        const uint64_t before = c->handle;
        int r = openAt(c, w, h);
        // A fresh picture: with an image in place of the camera, the host
        // asks for the image again after the first picture (ADR 0175).
        if (r == 0 && andruna_camera_picture != nullptr) r = andruna_camera_picture(c->handle);
        if (r == 0) r = andruna_camera_start(c->handle);
        if (r != 0) {
            jniThrowRuntimeException(env, "takePicture failed");
            return;
        }
        // Another size opened the camera anew, and its lens is free again.
        if (c->handle != before) focus = focusLocked(c, ANDRUNA_FOCUS_SCAN);
        handle = c->handle;
        size = static_cast<size_t>(c->open.width) * c->open.height * 3 / 2;
    }
    std::thread([held, handle, size, msgType, quality, rotation, focus] {
        Context* c = held.get();
        JNIEnv* env = threadEnv();
        std::vector<uint8_t> frame(size);
        struct andruna_camera_frame info = {};
        // The first frame may take seconds (a camera starting in low
        // light); a few more let the exposure settle, but only those that
        // come quickly, so a slow camera still takes the picture.
        int64_t n = andruna_camera_frame(handle, frame.data(), frame.size(), 20000000000LL,
                                         &info);
        const auto since = std::chrono::steady_clock::now();
        for (int i = 0; n >= 0 && (i < 3 || (focus != 0 && focusOutcome(info, focus) < 0 &&
                                             std::chrono::steady_clock::now() - since < kFocusLimit));
             i++) {
            struct andruna_camera_frame next = {};
            if (andruna_camera_frame(handle, frame.data(), frame.size(), 500000000LL, &next) <
                0) {
                break;
            }
            info = next;
        }
        andruna_camera_stop(handle);
        if (n < 0 || env == nullptr) {
            post(c, MSG_ERROR, 1 /* CAMERA_ERROR_UNKNOWN */, 0, nullptr);
            return;
        }
        if (msgType & MSG_SHUTTER) post(c, MSG_SHUTTER, 0, 0, nullptr);
        // No raw images: the notification without data, as the camera
        // service sends when raw is not available.
        if (msgType & MSG_RAW_IMAGE) post(c, MSG_RAW_IMAGE, 0, 0, nullptr);
        if (msgType & MSG_RAW_IMAGE_NOTIFY) post(c, MSG_RAW_IMAGE_NOTIFY, 0, 0, nullptr);
        if (msgType & MSG_COMPRESSED_IMAGE) {
            std::vector<uint8_t> jpeg(frame.size() + (1 << 16));
            int64_t j = andruna_camera_jpeg(frame.data(), info.width, info.height,
                                            static_cast<uint32_t>(quality), jpeg.data(),
                                            jpeg.size());
            if (j <= 0) {
                post(c, MSG_ERROR, 1, 0, nullptr);
                return;
            }
            j = static_cast<int64_t>(setJpegRotation(&jpeg, static_cast<size_t>(j), rotation));
            jbyteArray arr = env->NewByteArray(static_cast<jsize>(j));
            if (arr == nullptr) {
                env->ExceptionClear();
                return;
            }
            env->SetByteArrayRegion(arr, 0, static_cast<jsize>(j),
                                    reinterpret_cast<const jbyte*>(jpeg.data()));
            post(c, MSG_COMPRESSED_IMAGE, 0, 0, arr);
            env->DeleteLocalRef(arr);
        }
    }).detach();
}

void setParameters(JNIEnv* env, jobject thiz, jstring params) {
    const auto held = live(env, thiz);
    Context* c = held.get();
    if (c == nullptr) return;
    const char* s = params != nullptr ? env->GetStringUTFChars(params, nullptr) : nullptr;
    if (s == nullptr) {
        jniThrowRuntimeException(env, "setParameters failed");
        return;
    }
    Params p = unflatten(s);
    env->ReleaseStringUTFChars(params, s);
    std::lock_guard<std::mutex> g(c->lock);
    int w = 0, h = 0;
    bool ok = true;
    if (p.count("preview-size") && !(parseSize(p["preview-size"], &w, &h) && hasSize(*c->camera, w, h))) ok = false;
    if (p.count("picture-size") && !(parseSize(p["picture-size"], &w, &h) && hasSize(*c->camera, w, h))) ok = false;
    if (p.count("preview-format") && p["preview-format"] != "yuv420sp" && p["preview-format"] != "yuv420p") ok = false;
    const std::string focusMode = p.count("focus-mode") ? p["focus-mode"] : c->params["focus-mode"];
    if (c->camera->info.autofocus != 0) {
        if (focusMode != "auto" && focusMode != "continuous-picture" &&
            focusMode != "continuous-video") {
            ok = false;
        }
    } else if (focusMode != "fixed") {
        ok = false;
    }
    if (p.count("flash-mode") && !p["flash-mode"].empty() && p["flash-mode"] != "off") ok = false;
    if (!ok) {
        jniThrowRuntimeException(env, "setParameters failed");
        return;
    }
    // A continuous mode frees a lens autoFocus held.
    if (focusMode != c->params["focus-mode"] && focusMode != "auto" && c->focusNumber != 0) {
        c->focusWaits = false;
        focusLocked(c, ANDRUNA_FOCUS_RUN);
    }
    // The supported-value lists stay ours; the settings are the app's.
    for (auto& [k, v] : p) {
        if (k.size() > 7 && k.compare(k.size() - 7, 7, "-values") == 0) continue;
        if (k.rfind("max-", 0) == 0 || k.rfind("min-", 0) == 0 || k.find("supported") != std::string::npos) continue;
        c->params[k] = v;
    }
}

jstring getParameters(JNIEnv* env, jobject thiz) {
    const auto held = live(env, thiz);
    Context* c = held.get();
    if (c == nullptr) return nullptr;
    std::lock_guard<std::mutex> g(c->lock);
    return env->NewStringUTF(flatten(c->params).c_str());
}

void reconnect(JNIEnv*, jobject) {}
void lockNative(JNIEnv*, jobject) {}
void unlockNative(JNIEnv*, jobject) {}

void startSmoothZoom(JNIEnv* env, jobject, jint) {
    jniThrowRuntimeException(env, "start smooth zoom failed");
}
void stopSmoothZoom(JNIEnv* env, jobject) {
    jniThrowRuntimeException(env, "stop smooth zoom failed");
}

void setDisplayOrientation(JNIEnv* env, jobject thiz, jint degrees) {
    const auto held = live(env, thiz);
    Context* c = held.get();
    if (c == nullptr) return;
    std::lock_guard<std::mutex> g(c->lock);
    c->displayOrientation = ((degrees % 360) + 360) % 360 / 90 * 90;
}

jboolean enableShutterSound(JNIEnv*, jobject, jboolean) {
    return JNI_TRUE;
}

void startFaceDetection(JNIEnv* env, jobject, jint) {
    jniThrowRuntimeException(env, "start face detection failed");
}
void stopFaceDetection(JNIEnv*, jobject) {}
void enableFocusMoveCallback(JNIEnv*, jobject, jint) {}
void setAudioRestriction(JNIEnv*, jobject, jint) {}
jint getAudioRestriction(JNIEnv*, jobject) {
    return 0;
}

const JNINativeMethod kMethods[] = {
        {"_getNumberOfCameras", "(Landroid/os/Parcel;I)I", (void*)getNumberOfCameras},
        {"_getCameraInfo",
         "(ILandroid/content/res/CameraCompatibilityInfo;Landroid/os/Parcel;ILandroid/hardware/"
         "Camera$CameraInfo;)V",
         (void*)getCameraInfo},
        {"native_setup",
         "(Ljava/lang/Object;ILandroid/content/res/CameraCompatibilityInfo;ZLandroid/os/Parcel;I)I",
         (void*)setup},
        {"native_release", "()V", (void*)release},
        {"setPreviewSurface", "(Landroid/view/Surface;)V", (void*)setPreviewSurface},
        {"setPreviewTexture", "(Landroid/graphics/SurfaceTexture;)V", (void*)setPreviewTexture},
        {"setPreviewCallbackSurface", "(Landroid/view/Surface;)V",
         (void*)setPreviewCallbackSurface},
        {"startPreview", "()V", (void*)startPreviewNative},
        {"_stopPreview", "()V", (void*)stopPreviewNative},
        {"previewEnabled", "()Z", (void*)previewEnabled},
        {"setHasPreviewCallback", "(ZZ)V", (void*)setHasPreviewCallback},
        {"_addCallbackBuffer", "([BI)V", (void*)addCallbackBuffer},
        {"native_autoFocus", "()V", (void*)autoFocus},
        {"native_cancelAutoFocus", "()V", (void*)cancelAutoFocus},
        {"native_takePicture", "(I)V", (void*)takePicture},
        {"native_setParameters", "(Ljava/lang/String;)V", (void*)setParameters},
        {"native_getParameters", "()Ljava/lang/String;", (void*)getParameters},
        {"reconnect", "()V", (void*)reconnect},
        {"lock", "()V", (void*)lockNative},
        {"unlock", "()V", (void*)unlockNative},
        {"startSmoothZoom", "(I)V", (void*)startSmoothZoom},
        {"stopSmoothZoom", "()V", (void*)stopSmoothZoom},
        {"setDisplayOrientation", "(I)V", (void*)setDisplayOrientation},
        {"_enableShutterSound", "(Z)Z", (void*)enableShutterSound},
        {"_startFaceDetection", "(I)V", (void*)startFaceDetection},
        {"_stopFaceDetection", "()V", (void*)stopFaceDetection},
        {"enableFocusMoveCallback", "(I)V", (void*)enableFocusMoveCallback},
        {"setAudioRestriction", "(I)V", (void*)setAudioRestriction},
        {"getAudioRestriction", "()I", (void*)getAudioRestriction},
};

}  // namespace

// ---- CamcorderProfile and CameraProfile ---------------------------------
//
// The media profiles of the cameras (libmedia_jni's MediaProfiles natives
// in AOSP): the usual video sizes among each camera's, H.264 and AAC in
// MPEG-4 (ADR 0259), no time lapse or high speed. The JPEG quality levels
// are AOSP's defaults for a device without media_profiles.xml.

namespace profiles {

void nativeInit(JNIEnv*, jclass) {}

struct Profile {
    int quality, width, height, bitRate, frameRate;
};

constexpr int QUALITY_LOW = 0, QUALITY_HIGH = 1;
// From small to large. 480P is 720x480 or 640x480.
constexpr Profile kProfiles[] = {
        {7, 320, 240, 600000, 0},      {3, 352, 288, 800000, 0},
        {9, 640, 480, 2500000, 0},     {4, 640, 480, 2500000, 0},
        {4, 720, 480, 3000000, 0},     {5, 1280, 720, 8000000, 0},
        {6, 1920, 1080, 14000000, 0},  {8, 3840, 2160, 42000000, 0},
};
constexpr int kDuration = 60, MPEG_4 = 2, H264 = 2, AAC = 3;
constexpr int kAudioBitRate = 128000, kAudioRate = 48000, kAudioChannels = 1;

bool profileOf(jint cameraId, jint quality, Profile* out) {
    const auto all = legacyCameras();
    if (cameraId < 0 || static_cast<size_t>(cameraId) >= all.size()) return false;
    bool found = false;
    for (const Profile& p : kProfiles) {
        if (quality > QUALITY_HIGH && p.quality != quality) continue;
        for (const auto& m : all[cameraId]->modes) {
            if (static_cast<int>(m.width) != p.width || static_cast<int>(m.height) != p.height) {
                continue;
            }
            if (quality == QUALITY_LOW && found) return true;
            *out = p;
            out->frameRate = std::clamp<int>(m.max_fps, 1, 30);
            found = true;
            break;
        }
    }
    return found;
}

jboolean hasCamcorderProfile(JNIEnv*, jclass, jint cameraId, jint quality) {
    Profile p;
    return profileOf(cameraId, quality, &p) ? JNI_TRUE : JNI_FALSE;
}

jobject getCamcorderProfile(JNIEnv* env, jclass cls, jint cameraId, jint quality) {
    Profile p;
    if (!profileOf(cameraId, quality, &p)) {
        // What AOSP does when a camera has no profile at that quality.
        jniThrowRuntimeException(env, "Error retrieving camcorder profile params");
        return nullptr;
    }
    jmethodID make = env->GetMethodID(cls, "<init>", "(IIIIIIIIIIII)V");
    if (make == nullptr) return nullptr;
    return env->NewObject(cls, make, kDuration, quality, MPEG_4, H264, p.bitRate, p.frameRate,
                          p.width, p.height, AAC, kAudioBitRate, kAudioRate, kAudioChannels);
}

jobject getCamcorderProfiles(JNIEnv* env, jclass, jint cameraId, jint quality, jboolean) {
    Profile p;
    if (!profileOf(cameraId, quality, &p)) return nullptr;
    jclass video = env->FindClass("android/media/EncoderProfiles$VideoProfile");
    jclass audio = env->FindClass("android/media/EncoderProfiles$AudioProfile");
    jclass all = env->FindClass("android/media/EncoderProfiles");
    if (video == nullptr || audio == nullptr || all == nullptr) return nullptr;
    // No particular codec profile (-1); 4:2:0 (0), 8 bits, no HDR (0).
    jobject v = env->NewObject(video, env->GetMethodID(video, "<init>", "(IIIIIIIII)V"), H264,
                               p.width, p.height, p.frameRate, p.bitRate, -1, 0, 8, 0);
    jobject a = env->NewObject(audio, env->GetMethodID(audio, "<init>", "(IIIII)V"), AAC,
                               kAudioChannels, kAudioRate, kAudioBitRate, -1);
    if (v == nullptr || a == nullptr) return nullptr;
    jobjectArray vs = env->NewObjectArray(1, video, v);
    jobjectArray as = env->NewObjectArray(1, audio, a);
    if (vs == nullptr || as == nullptr) return nullptr;
    return env->NewObject(all,
                          env->GetMethodID(all, "<init>",
                                           "(II[Landroid/media/EncoderProfiles$VideoProfile;"
                                           "[Landroid/media/EncoderProfiles$AudioProfile;)V"),
                          kDuration, MPEG_4, vs, as);
}

constexpr jint kJpegQuality[] = {70, 80, 90};  // low, medium, high

jint numImageEncodingQualityLevels(JNIEnv*, jclass, jint cameraId) {
    return cameraId >= 0 && static_cast<size_t>(cameraId) < legacyCameras().size()
            ? static_cast<jint>(sizeof(kJpegQuality) / sizeof(kJpegQuality[0]))
            : 0;
}

jint imageEncodingQualityLevel(JNIEnv* env, jclass c, jint cameraId, jint index) {
    if (index < 0 || index >= numImageEncodingQualityLevels(env, c, cameraId)) {
        jniThrowException(env, "java/lang/IllegalArgumentException", "Invalid index");
        return -1;
    }
    return kJpegQuality[index];
}

const JNINativeMethod kCamcorder[] = {
        {"native_init", "()V", reinterpret_cast<void*>(nativeInit)},
        {"native_get_camcorder_profile", "(II)Landroid/media/CamcorderProfile;",
         reinterpret_cast<void*>(getCamcorderProfile)},
        {"native_get_camcorder_profiles", "(IIZ)Landroid/media/EncoderProfiles;",
         reinterpret_cast<void*>(getCamcorderProfiles)},
        {"native_has_camcorder_profile", "(II)Z", reinterpret_cast<void*>(hasCamcorderProfile)},
};

const JNINativeMethod kCamera[] = {
        {"native_init", "()V", reinterpret_cast<void*>(nativeInit)},
        {"native_get_num_image_encoding_quality_levels", "(I)I",
         reinterpret_cast<void*>(numImageEncodingQualityLevels)},
        {"native_get_image_encoding_quality_level", "(II)I",
         reinterpret_cast<void*>(imageEncodingQualityLevel)},
};

}  // namespace profiles

extern "C" __attribute__((visibility("default"))) int andruna_camera_record(
        JNIEnv* env, jobject camera, jobject preview, ANativeWindow* window, int width,
        int height) {
    const auto held = camera != nullptr ? context(env, camera) : andruna::Held<Context>();
    Context* c = held.get();
    std::unique_lock<std::mutex> control;
    if (c != nullptr) control = std::unique_lock<std::mutex>(c->control);
    if (c == nullptr || c->released.load()) {
        if (window != nullptr) releaseWindow(window);
        return -ENODEV;
    }
    stopRecording(c);
    if (window == nullptr) return 0;
    {
        std::lock_guard<std::mutex> d(c->recordLock);
        c->recordWindow = window;
        c->recordWidth = width;
        c->recordHeight = height;
    }
    c->recordThread = std::thread(recordLoop, c);
    if (!c->previewing.load()) {
        if (preview != nullptr && c->window == nullptr) {
            setWindow(c, surfaceWindow(env, preview), nullptr, env);
        }
        const int r = startPreview(c);
        if (r != 0) {
            stopRecording(c);
            return r;
        }
    }
    return 0;
}

int register_andruna_camera_legacy(JNIEnv* env) {
    andrunaRegisterNatives(env, "android/media/CamcorderProfile", profiles::kCamcorder,
                           sizeof(profiles::kCamcorder) / sizeof(profiles::kCamcorder[0]));
    andrunaRegisterNatives(env, "android/media/CameraProfile", profiles::kCamera,
                           sizeof(profiles::kCamera) / sizeof(profiles::kCamera[0]));
    jclass cls = env->FindClass("android/hardware/Camera");
    if (cls == nullptr) {
        env->ExceptionClear();
        return 0;
    }
    gFields.camera = static_cast<jclass>(env->NewGlobalRef(cls));
    gFields.context = env->GetFieldID(cls, "mNativeContext", "J");
    gFields.postEvent = env->GetStaticMethodID(
            cls, "postEventFromNative", "(Ljava/lang/Object;IIILjava/lang/Object;)V");
    jclass info = env->FindClass("android/hardware/Camera$CameraInfo");
    if (info != nullptr) {
        gFields.facing = env->GetFieldID(info, "facing", "I");
        gFields.orientation = env->GetFieldID(info, "orientation", "I");
        gFields.canDisableShutterSound = env->GetFieldID(info, "canDisableShutterSound", "Z");
        env->DeleteLocalRef(info);
    }
    if (env->ExceptionCheck() || gFields.context == nullptr || gFields.postEvent == nullptr ||
        gFields.facing == nullptr) {
        env->ExceptionClear();
        LOGW("android.hardware.Camera changed: natives not registered");
        env->DeleteLocalRef(cls);
        return 0;
    }
    env->DeleteLocalRef(cls);
    return andrunaRegisterNatives(env, "android/hardware/Camera", kMethods,
                                  sizeof(kMethods) / sizeof(kMethods[0]));
}
