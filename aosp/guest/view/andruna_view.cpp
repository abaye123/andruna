// Andruna's natives of android.view.Surface, android.view.SurfaceControl
// (with SurfaceControl.Transaction), android.view.SurfaceSession and
// android.graphics.BLASTBufferQueue (docs/decisions/0085).
//
// On Android these classes talk to SurfaceFlinger: a SurfaceControl is a
// layer, a BLASTBufferQueue queues the window's buffers and sends them to
// SurfaceFlinger in transactions. Andruna has no SurfaceFlinger. sysd's
// compositor owns the task window and hands its process a composition
// surface (ADR 0047, ADR 0055); the window service names it by id in the
// SurfaceControl it returns from relayout (the layer id), and this file
// gives the window's Surface andruna-gles' ANativeWindow for that surface
// (andruna_window_surface in libandruna_window.so), which HWUI renders into
// through EGL as on a device.
//
// - SurfaceControl's native object is a real libgui SurfaceControl, built
//   here without a SurfaceComposerClient (HWUI's renderer takes it as one);
//   it travels in libgui's parcel layout with a null client binder.
// - SurfaceControl.Transaction's native object is a real libgui
//   Transaction (libgui's apply drops a transaction under ANDRUNA,
//   patches/frameworks/native/0003). The setters of the layer properties
//   the compositor shows (position, z order, relative z order, visibility,
//   alpha, scale, crop, parent) are recorded here per transaction and
//   applied to this process's layer tree when the transaction is applied
//   or merged into a frame (docs/decisions/0120).
// - The layer tree: every control of the process is a layer. The window
//   service's controls are roots (the window's compositor surface); a
//   buffer layer made under a root (a SurfaceView's) gets a child surface
//   of the root's surface from the compositor (__andruna_child_surface in
//   andruna-app), and its position, order, crop and visibility, computed
//   down the tree as SurfaceFlinger does, go to the compositor whenever an
//   applied transaction changes them.
// - BLASTBufferQueue's native object is Andruna's (the renderer gets none,
//   patches/frameworks/base/0004); Surface's native object is the
//   ANativeWindow itself, so libandroid's ANativeWindow_fromSurface and
//   HWUI find it. Surface.lockCanvas draws into a CPU buffer of the window
//   that andruna-gles presents at unlockCanvasAndPost.
// - The NDK's ASurfaceControl and ASurfaceTransaction (libandroid forwards
//   them here) are controls and transactions of the same layer tree, with
//   AHardwareBuffer frames copied into child surfaces (docs/decisions/0121;
//   at the end of this file).
// - Every other native method of these classes is registered with a default
//   that does nothing and returns 0, false or null (logged once per method),
//   instead of throwing UnsatisfiedLinkError: they set layer properties
//   SurfaceFlinger would apply and display queries the display service
//   answers (docs/decisions/0085 lists them).

#include "andruna_view.h"

#include <android/hardware_buffer.h>
#include <android/native_window.h>
#include <android/rect.h>
#include <android/surface_control.h>
#include <android/surface_control_jni.h>
#include <android_runtime/AndroidRuntime.h>
#include <android_runtime/android_graphics_SurfaceTexture.h>
#include <com_android_graphics_libgui_flags.h>
#include <gui/IGraphicBufferProducer.h>
#include <gui/Surface.h>
#include <binder/Binder.h>
#include <binder/IBinder.h>
#include <binder/Parcel.h>
#include <dlfcn.h>
#include <gui/SurfaceComposerClient.h>
#include <gui/SurfaceControl.h>
#include <jni.h>
#include <log/log.h>
#include <system/window.h>
#include <time.h>
#include <unistd.h>

#include <algorithm>
#include <array>
#include <atomic>
#include <cmath>
#include <cstddef>
#include <cstring>
#include <iterator>
#include <map>
#include <mutex>
#include <set>
#include <string>
#include <thread>
#include <utility>
#include <vector>

// Host functions of andruna-app (crates/andruna-app/src/surfaces.rs,
// docs/decisions/0120): child surfaces of the window's compositor surfaces
// on the window channel. Weak: absent outside an app process.
struct AndrunaChildGeometry {
    uint64_t surface;
    int32_t x;
    int32_t y;
    float scaleX;
    float scaleY;
    int32_t subZ;
    uint32_t flags;  // kChildVisible, kChildCropped
    float alpha;
    int32_t crop[4];  // left, top, right, bottom (buffer pixels)
    uint32_t width;
    uint32_t height;
};
static_assert(sizeof(AndrunaChildGeometry) == 64, "layout shared with andruna-app");
static_assert(offsetof(AndrunaChildGeometry, subZ) == 24, "layout shared with andruna-app");
static_assert(offsetof(AndrunaChildGeometry, crop) == 36, "layout shared with andruna-app");
static_assert(offsetof(AndrunaChildGeometry, width) == 52, "layout shared with andruna-app");
extern "C" uint64_t __andruna_child_surface(uint64_t parent, uint32_t width, uint32_t height,
                                            uint32_t flags) __attribute__((weak));
extern "C" int __andruna_child_place(const AndrunaChildGeometry* g) __attribute__((weak));
extern "C" int __andruna_child_remove(uint64_t surface) __attribute__((weak));
// andruna-gles' resolver (the guest GLES stubs bind through it): the CPU
// buffers of windows (andruna_window_lock, andruna_window_unlock_and_post).
extern "C" void* __andruna_gles_resolve(const char* name) __attribute__((weak));
// opengl_register.cpp
int andruna_opengl_register(JNIEnv* env);
// image_buffers.cpp
void andruna_image_buffers_register(JNIEnv* env);
// libgui under ANDRUNA (patches/frameworks/native/0006): called when any
// transaction of the process is applied, merged or cleared.
extern "C" void andruna_libgui_transaction_hooks(void (*applied)(void*),
                                                 void (*merged)(void*, void*),
                                                 void (*cleared)(void*)) __attribute__((weak));

#undef LOG_TAG
#define LOG_TAG "AndrunaView"

using android::BBinder;
using android::IBinder;
using android::Parcel;
using android::sp;
using android::SurfaceComposerClient;
using android::SurfaceControl;
using Transaction = android::SurfaceComposerClient::Transaction;

namespace {

// The window service's metadata keys for the compositor surface id
// (org.andruna.server.WindowSession, low and high 32 bits).
constexpr int32_t kMetadataSurfaceLow = 0x414e0001;
constexpr int32_t kMetadataSurfaceHigh = 0x414e0002;
// How long a Surface waits for the compositor to attach its surface.
constexpr int kSurfaceWaitMs = 5000;
// java.lang.reflect.Modifier.NATIVE
constexpr jint kModifierNative = 0x100;

// The reference owner of the strong references held by Java objects.
int gRefOwner;

struct {
    jfieldID nativePtr;  // android.os.Parcel.mNativePtr
    jclass surface;
    jmethodID surfaceCtor;  // Surface(long)
    jclass transaction;
    jmethodID transactionCtor;  // SurfaceControl.Transaction(long)
    jclass illegalArgument;
} gJava;

Parcel* parcelOf(JNIEnv* env, jobject parcel) {
    if (parcel == nullptr) return nullptr;
    return reinterpret_cast<Parcel*>(env->GetLongField(parcel, gJava.nativePtr));
}

// --- compositor surfaces ------------------------------------------------------

using SurfaceFn = ANativeWindow* (*)(uint64_t, int);

SurfaceFn surfaceFn() {
    static SurfaceFn fn = [] {
        void* lib = dlopen("libandruna_window.so", RTLD_NOW);
        if (lib == nullptr) {
            ALOGW("libandruna_window.so: %s; windows have no surfaces", dlerror());
            return SurfaceFn(nullptr);
        }
        auto f = reinterpret_cast<SurfaceFn>(dlsym(lib, "andruna_window_surface"));
        if (f == nullptr) ALOGW("libandruna_window.so has no andruna_window_surface");
        return f;
    }();
    return fn;
}

std::mutex gWindowsLock;
// One window per compositor surface in this process (it holds a reference),
// so every Surface of a surface is the same ANativeWindow and the renderer
// keeps its EGL surface when ViewRootImpl recreates its BLASTBufferQueue.
std::map<uint64_t, ANativeWindow*> gWindows;

// The window of compositor surface `id` with one more reference for the
// caller; null when the surface is not there.
ANativeWindow* acquireWindow(uint64_t id) {
    if (id == 0) return nullptr;
    std::lock_guard<std::mutex> l(gWindowsLock);
    auto it = gWindows.find(id);
    ANativeWindow* w = nullptr;
    if (it != gWindows.end()) {
        w = it->second;
        int valid = 0;
        if (w->query(w, NATIVE_WINDOW_IS_VALID, &valid) == 0 && !valid) {
            // The compositor detached it (the window closed).
            w->common.decRef(&w->common);
            gWindows.erase(it);
            w = nullptr;
        }
    }
    if (w == nullptr) {
        SurfaceFn fn = surfaceFn();
        w = fn != nullptr ? fn(id, kSurfaceWaitMs) : nullptr;
        if (w == nullptr) {
            ALOGW("no compositor surface %llu in this process", (unsigned long long)id);
            return nullptr;
        }
        gWindows[id] = w;
    }
    w->common.incRef(&w->common);
    return w;
}

void releaseWindow(jlong ptr) {
    if (ptr == 0) return;
    auto* w = reinterpret_cast<ANativeWindow*>(ptr);
    w->common.decRef(&w->common);
}

uint64_t surfaceIdOf(const SurfaceControl* sc) {
    if (sc == nullptr) return 0;
    int32_t id = sc->getLayerId();
    return id > 0 ? uint64_t(id) : 0;
}

// The window's buffer queue: which control (and so which compositor
// surface) it is for. Frames go to the compositor through the window's
// swap chain, not through this object.
struct Bbq {
    std::mutex lock;
    std::string name;
    sp<SurfaceControl> sc;
};

uint64_t bbqSurfaceId(jlong ptr) {
    auto* q = reinterpret_cast<Bbq*>(ptr);
    if (q == nullptr) return 0;
    std::lock_guard<std::mutex> l(q->lock);
    return surfaceIdOf(q->sc.get());
}

// What libgui's SurfaceControl keeps private and its parcel carries: the
// size and format each control was made with (every control of the process
// is made here).
struct ControlInfo {
    uint32_t width;
    uint32_t height;
    uint32_t format;
};
std::mutex gControlsLock;
std::map<const SurfaceControl*, ControlInfo> gControls;

void noteControl(const SurfaceControl* sc, ControlInfo info) {
    std::lock_guard<std::mutex> l(gControlsLock);
    gControls[sc] = info;
}

ControlInfo controlInfo(const SurfaceControl* sc) {
    std::lock_guard<std::mutex> l(gControlsLock);
    auto it = gControls.find(sc);
    return it != gControls.end() ? it->second : ControlInfo{0, 0, 0};
}

// --- the layer tree (docs/decisions/0120) ---------------------------------------

// ISurfaceComposerClient's creation flags (android/gui/ISurfaceComposerClient.aidl).
constexpr uint32_t kCreateHidden = 0x00000004;
constexpr uint32_t kCreateOpaque = 0x00000400;
constexpr uint32_t kFxMask = 0x000F0000;
constexpr uint32_t kFxBufferQueue = 0x00000000;
constexpr uint32_t kFxBufferState = 0x00040000;
// layer_state_t's flags (Transaction.setFlags).
constexpr uint32_t kLayerHidden = 0x01;
constexpr uint32_t kLayerOpaque = 0x02;
// AndrunaChildGeometry::flags
constexpr uint32_t kChildVisible = 0x1;
constexpr uint32_t kChildCropped = 0x2;
// __andruna_child_surface's flags
constexpr uint32_t kChildOpaque = 0x1;

// A layer: what SurfaceFlinger would keep for a SurfaceControl's handle.
struct Layer {
    sp<IBinder> handle;
    // The parent and the layer the z order is relative to (by handle; the
    // references keep the handles, and so the keys, unique).
    sp<IBinder> parent;
    sp<IBinder> relative;
    bool hasRelative = false;
    int32_t z = 0;
    float x = 0, y = 0;    // position in the parent
    float sx = 1, sy = 1;  // the matrix's scale (rotation and skew are not shown)
    float alpha = 1;
    bool hidden = false;
    bool hasCrop = false;
    float crop[4] = {0, 0, 0, 0};  // in the layer's own space
    bool buffer = false;           // a buffer layer (BLAST)
    bool opaque = false;
    bool root = false;      // a window's surface, named by the window service
    uint64_t surface = 0;   // the compositor surface (root or child)
    uint32_t width = 0, height = 0;  // the buffer size
    int refs = 0;           // the Java SurfaceControl objects of the handle
    bool sent = false;
    AndrunaChildGeometry last{};
};

std::mutex gLayersLock;
std::map<IBinder*, Layer> gLayers;

Layer* layerLocked(IBinder* h) {
    auto it = gLayers.find(h);
    return it != gLayers.end() ? &it->second : nullptr;
}

IBinder* keyOf(const SurfaceControl* sc) {
    return sc != nullptr ? sc->getHandle().get() : nullptr;
}

// The root above `l` (following parents), or null when the layer is not
// under a window's surface.
const Layer* rootOfLocked(const Layer* l) {
    for (int depth = 0; l != nullptr && depth < 64; depth++) {
        if (l->root) return l;
        l = l->parent != nullptr ? layerLocked(l->parent.get()) : nullptr;
    }
    return nullptr;
}

// A layer's place in the z order under its root: the z values from the
// root down, following relative layers (SurfaceFlinger's relative z).
// False when the chain does not reach a root.
bool zPathLocked(const Layer* l, std::vector<int32_t>* out) {
    std::vector<int32_t> rev;
    for (int depth = 0; l != nullptr && depth < 64; depth++) {
        if (l->root) {
            out->assign(rev.rbegin(), rev.rend());
            return true;
        }
        rev.push_back(l->z);
        const sp<IBinder>& next = l->hasRelative ? l->relative : l->parent;
        l = next != nullptr ? layerLocked(next.get()) : nullptr;
    }
    return false;
}

// SurfaceFlinger's order of two z paths under one root: a layer's
// children with negative z are drawn below it, the others above.
bool zBelow(const std::vector<int32_t>& a, const std::vector<int32_t>& b) {
    size_t n = std::min(a.size(), b.size());
    for (size_t i = 0; i < n; i++) {
        if (a[i] != b[i]) return a[i] < b[i];
    }
    if (a.size() == b.size()) return false;
    // One is the other's ancestor in the z tree.
    return a.size() > b.size() ? a[n] < 0 : b[n] >= 0;
}

// Where a child surface's buffer goes in its root's surface: position,
// scale, alpha, visibility and crop, combined down the tree.
AndrunaChildGeometry geometryLocked(const Layer& b, int32_t subZ) {
    AndrunaChildGeometry g{};
    g.surface = b.surface;
    g.subZ = subZ;
    g.width = b.width > 0 ? b.width : 1;
    g.height = b.height > 0 ? b.height : 1;
    // Buffer space to the current layer's parent space: p -> o + s * p.
    float ox = 0, oy = 0, s_x = 1, s_y = 1, alpha = 1;
    bool visible = true;
    // The crop in buffer space.
    float c[4] = {-1e9f, -1e9f, 1e9f, 1e9f};
    const Layer* l = &b;
    bool reached = false;
    for (int depth = 0; l != nullptr && depth < 64; depth++) {
        if (l->root) {
            reached = true;
            break;
        }
        if (l->hasCrop && s_x != 0 && s_y != 0) {
            // The layer's crop is in its own space, where buffer points
            // are at o + s * p (before this layer's own position).
            float lc[4] = {(l->crop[0] - ox) / s_x, (l->crop[1] - oy) / s_y,
                           (l->crop[2] - ox) / s_x, (l->crop[3] - oy) / s_y};
            c[0] = std::max(c[0], std::min(lc[0], lc[2]));
            c[1] = std::max(c[1], std::min(lc[1], lc[3]));
            c[2] = std::min(c[2], std::max(lc[0], lc[2]));
            c[3] = std::min(c[3], std::max(lc[1], lc[3]));
        }
        ox = l->x + l->sx * ox;
        oy = l->y + l->sy * oy;
        s_x *= l->sx;
        s_y *= l->sy;
        alpha *= l->alpha;
        visible = visible && !l->hidden;
        l = l->parent != nullptr ? layerLocked(l->parent.get()) : nullptr;
    }
    g.x = int32_t(std::lround(ox));
    g.y = int32_t(std::lround(oy));
    g.scaleX = s_x;
    g.scaleY = s_y;
    g.alpha = alpha;
    bool cropped = c[0] > -1e9f || c[1] > -1e9f || c[2] < 1e9f || c[3] < 1e9f;
    if (cropped) {
        g.crop[0] = int32_t(std::floor(std::max(c[0], 0.f)));
        g.crop[1] = int32_t(std::floor(std::max(c[1], 0.f)));
        g.crop[2] = int32_t(std::ceil(std::min(c[2], float(g.width))));
        g.crop[3] = int32_t(std::ceil(std::min(c[3], float(g.height))));
        if (g.crop[2] <= g.crop[0] || g.crop[3] <= g.crop[1]) visible = false;
    }
    g.flags = (reached && visible && alpha > 0 ? kChildVisible : 0) |
              (cropped ? kChildCropped : 0);
    return g;
}

bool sameGeometry(const AndrunaChildGeometry& a, const AndrunaChildGeometry& b) {
    return std::memcmp(&a, &b, sizeof(a)) == 0;
}

// Sends the geometry of every child surface that changed. Called with the
// lock held after the tree changed; the host function does not block.
void flushLocked() {
    if (__andruna_child_place == nullptr) return;
    // The child surfaces of each root surface, in z order.
    std::map<uint64_t, std::vector<std::pair<std::vector<int32_t>, Layer*>>> byRoot;
    for (auto& [key, l] : gLayers) {
        if (l.root || !l.buffer || l.surface == 0) continue;
        const Layer* r = rootOfLocked(&l);
        std::vector<int32_t> path;
        if (r == nullptr || !zPathLocked(&l, &path)) {
            // Detached: hidden, wherever it was.
            AndrunaChildGeometry g = l.sent ? l.last : geometryLocked(l, 0);
            g.flags &= ~kChildVisible;
            if (!l.sent || !sameGeometry(g, l.last)) {
                __andruna_child_place(&g);
                l.last = g;
                l.sent = true;
            }
            continue;
        }
        byRoot[r->surface].emplace_back(std::move(path), &l);
    }
    for (auto& [root, kids] : byRoot) {
        std::stable_sort(kids.begin(), kids.end(),
                         [](const auto& a, const auto& b) { return zBelow(a.first, b.first); });
        // Below the root's own content: -n..-1; above it: 1..m.
        int32_t below = 0;
        for (auto& k : kids) {
            if (zBelow(k.first, {})) below++;
        }
        int32_t next = -below;
        for (auto& [path, l] : kids) {
            int32_t subZ = next++;
            if (subZ >= 0) subZ++;
            AndrunaChildGeometry g = geometryLocked(*l, subZ);
            if (!l->sent || !sameGeometry(g, l->last)) {
                if (!l->sent || (g.flags ^ l->last.flags) & kChildVisible) {
                    ALOGI("child surface %llu: %s at %d,%d %ux%u z %d", (unsigned long long)g.surface,
                          (g.flags & kChildVisible) ? "shown" : "hidden", g.x, g.y, g.width,
                          g.height, g.subZ);
                }
                __andruna_child_place(&g);
                l->last = g;
                l->sent = true;
            }
        }
    }
}

// The layer of a control made or read in this process: a new one, or one
// more reference to its handle's.
void addLayer(const sp<SurfaceControl>& sc, Layer init) {
    IBinder* key = keyOf(sc.get());
    if (key == nullptr) return;
    std::lock_guard<std::mutex> l(gLayersLock);
    Layer* existing = layerLocked(key);
    if (existing != nullptr) {
        existing->refs++;
        return;
    }
    init.handle = sc->getHandle();
    init.refs = 1;
    gLayers.emplace(key, std::move(init));
}

void retainLayer(const SurfaceControl* sc) {
    std::lock_guard<std::mutex> l(gLayersLock);
    if (Layer* layer = layerLocked(keyOf(sc))) layer->refs++;
}

// Drops layers no control and no other layer refers to; a removed child
// surface goes from the compositor. Called with the lock held.
void collectLocked() {
    for (bool again = true; again;) {
        again = false;
        std::set<IBinder*> referenced;
        for (auto& [key, l] : gLayers) {
            if (l.parent != nullptr) referenced.insert(l.parent.get());
            if (l.relative != nullptr) referenced.insert(l.relative.get());
        }
        for (auto it = gLayers.begin(); it != gLayers.end();) {
            Layer& l = it->second;
            if (l.refs > 0 || referenced.count(it->first) != 0) {
                ++it;
                continue;
            }
            if (!l.root && l.surface != 0 && __andruna_child_remove != nullptr) {
                __andruna_child_remove(l.surface);
            }
            it = gLayers.erase(it);
            again = true;
        }
    }
}

void releaseLayer(const SurfaceControl* sc) {
    std::lock_guard<std::mutex> l(gLayersLock);
    Layer* layer = layerLocked(keyOf(sc));
    if (layer == nullptr) return;
    if (--layer->refs <= 0) {
        layer->refs = 0;
        collectLocked();
        flushLocked();
    }
}

// The compositor surface of the root above `parent`, 0 when none.
uint64_t rootSurfaceOf(const SurfaceControl* parent) {
    std::lock_guard<std::mutex> l(gLayersLock);
    const Layer* r = rootOfLocked(layerLocked(keyOf(parent)));
    return r != nullptr ? r->surface : 0;
}

bool opaqueFormat(int32_t format) {
    switch (format) {
        case -1:  // PixelFormat.OPAQUE
        case 2:   // RGBX_8888
        case 3:   // RGB_888
        case 4:   // RGB_565
            return true;
        default:
            return false;
    }
}

// A recorded transaction setter (applied when the transaction is).
struct LayerOp {
    enum Kind { Position, Z, RelativeZ, Flags, Alpha, Matrix, Crop, Reparent } kind;
    sp<IBinder> layer;
    sp<IBinder> other;  // RelativeZ: relative to; Reparent: the new parent
    float f[4] = {0, 0, 0, 0};
    int32_t i[2] = {0, 0};
};

std::mutex gOpsLock;
std::map<const Transaction*, std::vector<LayerOp>> gOps;

// Listeners a transaction calls once applied (global references): its
// commit (SurfaceControl.TransactionCommittedListener) and the window
// infos report (a Runnable). Nothing is latched or presented later, so both
// mean "applied" here.
struct Listener {
    enum Kind { Committed, WindowInfos } kind;
    jobject object;
};
std::map<const Transaction*, std::vector<Listener>> gListeners;

struct {
    jmethodID onTransactionCommitted;  // TransactionCommittedListener
    jmethodID run;                     // Runnable
} gListenerMethods;

JNIEnv* attachedEnv(bool* attached) {
    *attached = false;
    JavaVM* vm = android::AndroidRuntime::getJavaVM();
    if (vm == nullptr) return nullptr;
    JNIEnv* env = nullptr;
    if (vm->GetEnv(reinterpret_cast<void**>(&env), JNI_VERSION_1_4) == JNI_OK) return env;
    JavaVMAttachArgs args = {JNI_VERSION_1_4, "AndrunaTransactionCallbacks", nullptr};
    if (vm->AttachCurrentThreadAsDaemon(&env, &args) != JNI_OK) return nullptr;
    *attached = true;
    return env;
}

void deleteListeners(std::vector<Listener> listeners) {
    if (listeners.empty()) return;
    bool attached = false;
    JNIEnv* env = attachedEnv(&attached);
    if (env == nullptr) return;
    for (Listener& l : listeners) env->DeleteGlobalRef(l.object);
    if (attached) android::AndroidRuntime::getJavaVM()->DetachCurrentThread();
}

// Calls an applied transaction's listeners on a thread of their own, as
// SurfaceFlinger's callbacks arrive on a Binder thread: the listeners post
// to their executors, which may run inline.
void callListeners(std::vector<Listener> listeners) {
    if (listeners.empty()) return;
    std::thread([listeners = std::move(listeners)] {
        bool attached = false;
        JNIEnv* env = attachedEnv(&attached);
        if (env == nullptr) return;
        for (const Listener& l : listeners) {
            jmethodID m = l.kind == Listener::Committed ? gListenerMethods.onTransactionCommitted
                                                        : gListenerMethods.run;
            if (m != nullptr) env->CallVoidMethod(l.object, m);
            if (env->ExceptionCheck()) {
                ALOGE("a transaction listener threw");
                env->ExceptionDescribe();
                env->ExceptionClear();
            }
            env->DeleteGlobalRef(l.object);
        }
        if (attached) android::AndroidRuntime::getJavaVM()->DetachCurrentThread();
    }).detach();
}

std::vector<Listener> takeListeners(const Transaction* t) {
    std::lock_guard<std::mutex> l(gOpsLock);
    auto it = gListeners.find(t);
    if (it == gListeners.end()) return {};
    std::vector<Listener> v = std::move(it->second);
    gListeners.erase(it);
    return v;
}

void addListener(JNIEnv* env, jlong t, jobject listener, Listener::Kind kind) {
    auto* tr = reinterpret_cast<Transaction*>(t);
    if (tr == nullptr || listener == nullptr) return;
    jobject g = env->NewGlobalRef(listener);
    std::lock_guard<std::mutex> l(gOpsLock);
    gListeners[tr].push_back({kind, g});
}

void recordOp(jlong t, jlong sc, LayerOp op) {
    auto* tr = reinterpret_cast<Transaction*>(t);
    auto* control = reinterpret_cast<SurfaceControl*>(sc);
    if (tr == nullptr || control == nullptr) return;
    op.layer = control->getHandle();
    std::lock_guard<std::mutex> l(gOpsLock);
    gOps[tr].push_back(std::move(op));
}

std::vector<LayerOp> takeOps(const Transaction* t) {
    std::lock_guard<std::mutex> l(gOpsLock);
    auto it = gOps.find(t);
    if (it == gOps.end()) return {};
    std::vector<LayerOp> ops = std::move(it->second);
    gOps.erase(it);
    return ops;
}

// What an NDK transaction holds besides its setters (the NDK's
// ASurfaceTransaction, at the end of this file): buffers and callbacks.
struct NdkBuffer {
    sp<SurfaceControl> sc;
    AHardwareBuffer* buffer = nullptr;  // one reference
    int fence = -1;
    void* releaseContext = nullptr;
    ASurfaceTransaction_OnBufferRelease release = nullptr;
};
struct NdkCallback {
    bool commit;  // OnCommit, else OnComplete
    void* context;
    ASurfaceTransaction_OnComplete func;  // the same type as OnCommit
};
struct NdkState {
    std::vector<NdkBuffer> buffers;
    std::vector<NdkCallback> callbacks;
    // The controls the transaction changed, for its stats.
    std::vector<sp<SurfaceControl>> controls;
};
NdkState takeNdk(const Transaction* t);
void applyOpsLocked(std::vector<LayerOp>& ops);
void dropNdk(const Transaction* t);
void mergeNdk(const Transaction* into, const Transaction* from);
bool presentNdkBuffers(NdkState& ndk);
void completeNdk(NdkState ndk);

// Applies a transaction's recorded setters to the layer tree and sends
// what changed to the compositor; then the NDK's buffers and callbacks.
void applyOps(const Transaction* t) {
    callListeners(takeListeners(t));
    std::vector<LayerOp> ops = takeOps(t);
    NdkState ndk = takeNdk(t);
    if (!ops.empty()) {
        std::lock_guard<std::mutex> l(gLayersLock);
        applyOpsLocked(ops);
    }
    // A buffer layer's first buffer makes its child surface; the geometry
    // goes to the compositor after the buffers, so a child surface shows
    // with its content.
    bool buffers = presentNdkBuffers(ndk);
    if (!ops.empty() || buffers) {
        std::lock_guard<std::mutex> l(gLayersLock);
        flushLocked();
    }
    completeNdk(std::move(ndk));
}

void applyOpsLocked(std::vector<LayerOp>& ops) {
    for (LayerOp& op : ops) {
        Layer* layer = layerLocked(op.layer.get());
        if (layer == nullptr) continue;
        switch (op.kind) {
            case LayerOp::Position:
                layer->x = op.f[0];
                layer->y = op.f[1];
                break;
            case LayerOp::Z:
                layer->z = op.i[0];
                layer->hasRelative = false;
                layer->relative = nullptr;
                break;
            case LayerOp::RelativeZ:
                layer->z = op.i[0];
                layer->hasRelative = op.other != nullptr;
                layer->relative = op.other;
                break;
            case LayerOp::Flags: {
                uint32_t flags = uint32_t(op.i[0]), mask = uint32_t(op.i[1]);
                if (mask & kLayerHidden) layer->hidden = (flags & kLayerHidden) != 0;
                if (mask & kLayerOpaque) layer->opaque = (flags & kLayerOpaque) != 0;
                break;
            }
            case LayerOp::Alpha:
                layer->alpha = op.f[0];
                break;
            case LayerOp::Matrix:
                layer->sx = op.f[0];
                layer->sy = op.f[1];
                break;
            case LayerOp::Crop:
                // An invalid rectangle (right < left) removes the crop.
                layer->hasCrop = op.f[2] >= op.f[0] && op.f[3] >= op.f[1];
                std::copy(op.f, op.f + 4, layer->crop);
                break;
            case LayerOp::Reparent:
                layer->parent = op.other;
                break;
        }
    }
    collectLocked();
}

void dropOps(const Transaction* t) {
    deleteListeners(takeListeners(t));
    dropNdk(t);
    std::lock_guard<std::mutex> l(gOpsLock);
    gOps.erase(t);
}

void mergeOps(const Transaction* into, const Transaction* from) {
    mergeNdk(into, from);
    std::lock_guard<std::mutex> l(gOpsLock);
    if (auto li = gListeners.find(from); li != gListeners.end()) {
        std::vector<Listener> moved = std::move(li->second);
        gListeners.erase(li);
        auto& dst = gListeners[into];
        dst.insert(dst.end(), moved.begin(), moved.end());
    }
    auto it = gOps.find(from);
    if (it == gOps.end()) return;
    std::vector<LayerOp> ops = std::move(it->second);
    gOps.erase(it);
    auto& dst = gOps[into];
    for (LayerOp& op : ops) dst.push_back(std::move(op));
}

// The buffer size of a layer (BLASTBufferQueue.update, setBufferSize).
void setLayerSize(const SurfaceControl* sc, uint32_t w, uint32_t h) {
    std::lock_guard<std::mutex> l(gLayersLock);
    Layer* layer = layerLocked(keyOf(sc));
    if (layer == nullptr || (layer->width == w && layer->height == h)) return;
    layer->width = w;
    layer->height = h;
    if (!layer->root) flushLocked();
}

// --- android.view.Surface -----------------------------------------------------

// Surface(SurfaceTexture): a libgui Surface on the SurfaceTexture's buffer
// queue (a TextureView's, in this process, docs/decisions/0120). It is an
// ANativeWindow like the compositor's: EGL renders into it and lockCanvas
// locks its buffers.
jlong Surface_createFromSurfaceTexture(JNIEnv* env, jclass, jobject st) {
#if COM_ANDROID_GRAPHICS_LIBGUI_FLAGS(WB_SURFACETEXTURE)
    sp<android::Surface> surface = android::SurfaceTexture_getSurface(env, st);
#else
    sp<android::IGraphicBufferProducer> producer = android::SurfaceTexture_getProducer(env, st);
    sp<android::Surface> surface =
            producer != nullptr ? sp<android::Surface>::make(producer, true) : nullptr;
#endif
    if (surface == nullptr) {
        env->ThrowNew(gJava.illegalArgument, "SurfaceTexture has already been released");
        return 0;
    }
    ANativeWindow* w = surface.get();
    w->common.incRef(&w->common);
    return reinterpret_cast<jlong>(w);
}

jlong Surface_createFromSurfaceControl(JNIEnv*, jclass, jlong sc) {
    return reinterpret_cast<jlong>(acquireWindow(surfaceIdOf(reinterpret_cast<SurfaceControl*>(sc))));
}

// The surface's window; `current` (owned by the Java object) when it is
// the same one.
jlong windowFor(jlong current, uint64_t id) {
    ANativeWindow* w = acquireWindow(id);
    if (w != nullptr && reinterpret_cast<jlong>(w) == current) {
        w->common.decRef(&w->common);
        return current;
    }
    return reinterpret_cast<jlong>(w);
}

jlong Surface_getFromSurfaceControl(JNIEnv*, jclass, jlong surface, jlong sc) {
    return windowFor(surface, surfaceIdOf(reinterpret_cast<SurfaceControl*>(sc)));
}

jlong Surface_getFromBlastBufferQueue(JNIEnv*, jclass, jlong surface, jlong bbq) {
    return windowFor(surface, bbqSurfaceId(bbq));
}

void Surface_release(JNIEnv*, jclass, jlong ptr) {
    releaseWindow(ptr);
}

jboolean Surface_isValid(JNIEnv*, jclass, jlong ptr) {
    if (ptr == 0) return JNI_FALSE;
    auto* w = reinterpret_cast<ANativeWindow*>(ptr);
    int valid = 1;
    w->query(w, NATIVE_WINDOW_IS_VALID, &valid);
    return valid ? JNI_TRUE : JNI_FALSE;
}

jint Surface_query(jlong ptr, int what) {
    if (ptr == 0) return 0;
    auto* w = reinterpret_cast<ANativeWindow*>(ptr);
    int v = 0;
    return w->query(w, what, &v) == 0 ? v : 0;
}

jint Surface_getWidth(JNIEnv*, jclass, jlong ptr) {
    return Surface_query(ptr, NATIVE_WINDOW_WIDTH);
}

jint Surface_getHeight(JNIEnv*, jclass, jlong ptr) {
    return Surface_query(ptr, NATIVE_WINDOW_HEIGHT);
}

// --- CPU drawing (Surface.lockCanvas, docs/decisions/0120) ---

using LockFn = int (*)(ANativeWindow*, ANativeWindow_Buffer*, ARect*);
using PostFn = int (*)(ANativeWindow*);
using DisconnectFn = void (*)(ANativeWindow*);
// libhwui's ACanvas (android/graphics/canvas.h).
struct ACanvas;
using CanvasFromJavaFn = ACanvas* (*)(JNIEnv*, jobject);
using CanvasSetBufferFn = bool (*)(ACanvas*, const ANativeWindow_Buffer*, int32_t);
using CanvasClipRectFn = void (*)(ACanvas*, const ARect*, bool);
using CanvasTakesFormatFn = bool (*)(int32_t);

struct CpuDrawing {
    LockFn lock = nullptr;
    PostFn post = nullptr;
    DisconnectFn disconnect = nullptr;
    CanvasFromJavaFn canvas = nullptr;
    CanvasSetBufferFn setBuffer = nullptr;
    CanvasClipRectFn clipRect = nullptr;
    CanvasTakesFormatFn takesFormat = nullptr;
};

const CpuDrawing& cpuDrawing() {
    static CpuDrawing d = [] {
        CpuDrawing c;
        if (__andruna_gles_resolve != nullptr) {
            c.lock = reinterpret_cast<LockFn>(__andruna_gles_resolve("andruna_window_lock"));
            c.post = reinterpret_cast<PostFn>(
                    __andruna_gles_resolve("andruna_window_unlock_and_post"));
            c.disconnect = reinterpret_cast<DisconnectFn>(
                    __andruna_gles_resolve("andruna_window_disconnect_cpu"));
        }
        void* hwui = dlopen("libhwui.so", RTLD_NOW);
        if (hwui != nullptr) {
            c.canvas = reinterpret_cast<CanvasFromJavaFn>(
                    dlsym(hwui, "ACanvas_getNativeHandleFromJava"));
            c.setBuffer = reinterpret_cast<CanvasSetBufferFn>(dlsym(hwui, "ACanvas_setBuffer"));
            c.clipRect = reinterpret_cast<CanvasClipRectFn>(dlsym(hwui, "ACanvas_clipRect"));
            c.takesFormat = reinterpret_cast<CanvasTakesFormatFn>(
                    dlsym(hwui, "ACanvas_isSupportedPixelFormat"));
        }
        if (c.lock == nullptr || c.post == nullptr || c.canvas == nullptr ||
            c.setBuffer == nullptr || c.clipRect == nullptr) {
            ALOGW("no CPU drawing into windows (andruna-gles or libhwui lacks it)");
        }
        return c;
    }();
    return d;
}

struct {
    jfieldID left, top, right, bottom;  // android.graphics.Rect
} gRect;

// Windows locked through their libgui buffer queue (not the compositor's).
std::mutex gQueueLockedLock;
std::set<ANativeWindow*> gQueueLocked;

int postBuffer(ANativeWindow* w) {
    {
        std::lock_guard<std::mutex> l(gQueueLockedLock);
        if (gQueueLocked.erase(w) != 0) return ANativeWindow_unlockAndPost(w);
    }
    const CpuDrawing& d = cpuDrawing();
    return d.post != nullptr ? d.post(w) : -EINVAL;
}

// Surface.lockCanvas: the window's CPU buffer, kept between frames so the
// pixels outside the dirty rectangle stay (as Android copies them back),
// as the canvas's bitmap. Returns the window with one more reference,
// which unlockCanvasAndPost gets and Surface releases.
jlong Surface_lockCanvas(JNIEnv* env, jclass, jlong ptr, jobject canvasObj, jobject dirtyObj) {
    auto* w = reinterpret_cast<ANativeWindow*>(ptr);
    const CpuDrawing& d = cpuDrawing();
    if (w == nullptr || d.lock == nullptr || d.canvas == nullptr || d.setBuffer == nullptr) {
        env->ThrowNew(gJava.illegalArgument, "Andruna: the surface has no CPU buffer");
        return 0;
    }
    ARect dirty{};
    ARect* dirtyPtr = nullptr;
    if (dirtyObj != nullptr && gRect.left != nullptr) {
        dirty.left = env->GetIntField(dirtyObj, gRect.left);
        dirty.top = env->GetIntField(dirtyObj, gRect.top);
        dirty.right = env->GetIntField(dirtyObj, gRect.right);
        dirty.bottom = env->GetIntField(dirtyObj, gRect.bottom);
        if (dirty.right > dirty.left && dirty.bottom > dirty.top) dirtyPtr = &dirty;
    }
    ANativeWindow_Buffer buffer{};
    int err = d.lock(w, &buffer, dirtyPtr);
    if (err == -ENODEV) {
        // Not a compositor surface: a libgui Surface (a SurfaceTexture's or
        // an ImageReader's), whose buffers are locked through its queue. As
        // on Android they are RGBA_8888 when the consumer has no format for
        // a canvas.
        if (d.takesFormat != nullptr && !d.takesFormat(ANativeWindow_getFormat(w))) {
            native_window_set_buffers_format(w, HAL_PIXEL_FORMAT_RGBA_8888);
        }
        err = ANativeWindow_lock(w, &buffer, dirtyPtr);
        if (err == 0) {
            std::lock_guard<std::mutex> l(gQueueLockedLock);
            gQueueLocked.insert(w);
        }
    }
    if (err != 0) {
        env->ThrowNew(gJava.illegalArgument, "Andruna: the surface's CPU buffer is not available");
        return 0;
    }
    ACanvas* canvas = d.canvas(env, canvasObj);
    if (canvas == nullptr || !d.setBuffer(canvas, &buffer, 0 /* ADATASPACE_UNKNOWN */)) {
        postBuffer(w);
        env->ThrowNew(gJava.illegalArgument, "Andruna: no canvas for the CPU buffer");
        return 0;
    }
    if (dirtyPtr != nullptr && d.clipRect != nullptr) d.clipRect(canvas, dirtyPtr, false);
    if (dirtyObj != nullptr && gRect.left != nullptr) {
        ARect out = dirtyPtr != nullptr ? dirty : ARect{0, 0, buffer.width, buffer.height};
        env->SetIntField(dirtyObj, gRect.left, out.left);
        env->SetIntField(dirtyObj, gRect.top, out.top);
        env->SetIntField(dirtyObj, gRect.right, out.right);
        env->SetIntField(dirtyObj, gRect.bottom, out.bottom);
    }
    w->common.incRef(&w->common);
    return ptr;
}

void Surface_unlockCanvasAndPost(JNIEnv* env, jclass, jlong ptr, jobject canvasObj) {
    auto* w = reinterpret_cast<ANativeWindow*>(ptr);
    const CpuDrawing& d = cpuDrawing();
    if (w == nullptr) return;
    if (d.canvas != nullptr && d.setBuffer != nullptr) {
        if (ACanvas* canvas = d.canvas(env, canvasObj)) d.setBuffer(canvas, nullptr, 0);
    }
    int err = postBuffer(w);
    if (err != 0) ALOGW("unlockCanvasAndPost: %d", err);
}

// A Surface in a parcel: the window is this process's own, so another
// process gets no surface from it.
void Surface_writeToParcel(JNIEnv* env, jclass, jlong, jobject parcel) {
    if (Parcel* p = parcelOf(env, parcel)) p->writeInt32(0);
}

jlong Surface_readFromParcel(JNIEnv* env, jclass, jlong ptr, jobject parcel) {
    if (Parcel* p = parcelOf(env, parcel)) p->readInt32();
    releaseWindow(ptr);
    return 0;
}

jint Surface_setScalingMode(JNIEnv*, jclass, jlong ptr, jint mode) {
    if (ptr == 0) return -EINVAL;
    auto* w = reinterpret_cast<ANativeWindow*>(ptr);
    return w->perform(w, NATIVE_WINDOW_SET_SCALING_MODE, int(mode));
}

void Surface_allocateBuffers(JNIEnv*, jclass, jlong) {}

jint Surface_forceScopedDisconnect(JNIEnv*, jclass, jlong) {
    return 0;
}

jlong Surface_getNextFrameNumber(JNIEnv*, jclass, jlong) {
    return 0;
}

const JNINativeMethod kSurfaceMethods[] = {
        {"nativeCreateFromSurfaceControl", "(J)J", (void*)Surface_createFromSurfaceControl},
        {"nativeCreateFromSurfaceTexture", "(Landroid/graphics/SurfaceTexture;)J",
         (void*)Surface_createFromSurfaceTexture},
        {"nativeGetFromSurfaceControl", "(JJ)J", (void*)Surface_getFromSurfaceControl},
        {"nativeGetFromBlastBufferQueue", "(JJ)J", (void*)Surface_getFromBlastBufferQueue},
        {"nativeRelease", "(J)V", (void*)Surface_release},
        {"nativeDestroy", "(J)V", (void*)Surface_release},
        {"nativeIsValid", "(J)Z", (void*)Surface_isValid},
        {"nativeGetWidth", "(J)I", (void*)Surface_getWidth},
        {"nativeGetHeight", "(J)I", (void*)Surface_getHeight},
        {"nativeLockCanvas", "(JLandroid/graphics/Canvas;Landroid/graphics/Rect;)J",
         (void*)Surface_lockCanvas},
        {"nativeUnlockCanvasAndPost", "(JLandroid/graphics/Canvas;)V",
         (void*)Surface_unlockCanvasAndPost},
        {"nativeReadFromParcel", "(JLandroid/os/Parcel;)J", (void*)Surface_readFromParcel},
        {"nativeWriteToParcel", "(JLandroid/os/Parcel;)V", (void*)Surface_writeToParcel},
        {"nativeSetScalingMode", "(JI)I", (void*)Surface_setScalingMode},
        {"nativeAllocateBuffers", "(J)V", (void*)Surface_allocateBuffers},
        {"nativeForceScopedDisconnect", "(J)I", (void*)Surface_forceScopedDisconnect},
        {"nativeGetNextFrameNumber", "(J)J", (void*)Surface_getNextFrameNumber},
};

// --- android.view.SurfaceControl ----------------------------------------------

jlong holdControl(const sp<SurfaceControl>& sc) {
    if (sc == nullptr) return 0;
    sc->incStrong(&gRefOwner);
    return reinterpret_cast<jlong>(sc.get());
}

// Reads the int metadata the window service set (SurfaceControl's metadata
// parcel: count, then key and a 4-byte array per entry).
uint64_t surfaceIdFromMetadata(Parcel* p) {
    if (p == nullptr || p->dataAvail() < sizeof(int32_t)) return 0;
    int32_t n = p->readInt32();
    uint32_t low = 0, high = 0;
    for (int32_t i = 0; i < n && p->dataAvail() > 0; i++) {
        int32_t key = p->readInt32();
        std::vector<uint8_t> v;
        if (p->readByteVector(&v) != android::OK) break;
        uint32_t value = 0;
        if (v.size() == sizeof(value)) std::memcpy(&value, v.data(), sizeof(value));
        if (key == kMetadataSurfaceLow) low = value;
        if (key == kMetadataSurfaceHigh) high = value;
    }
    return (uint64_t(high) << 32) | low;
}

jlong SurfaceControl_create(JNIEnv* env, jclass, jobject /*session*/, jstring jname, jint w,
                            jint h, jint format, jint flags, jlong parentPtr,
                            jobject metadata) {
    std::string name;
    if (jname != nullptr) {
        const char* s = env->GetStringUTFChars(jname, nullptr);
        if (s != nullptr) {
            name = s;
            env->ReleaseStringUTFChars(jname, s);
        }
    }
    uint64_t id = surfaceIdFromMetadata(parcelOf(env, metadata));
    if (id > uint64_t(INT32_MAX)) {
        ALOGE("compositor surface id %llu does not fit a layer id", (unsigned long long)id);
        id = 0;
    }
    auto* parent = reinterpret_cast<SurfaceControl*>(parentPtr);
    Layer layer;
    layer.root = id != 0;
    layer.surface = id;
    layer.hidden = !layer.root && (uint32_t(flags) & kCreateHidden) != 0;
    layer.opaque = (uint32_t(flags) & kCreateOpaque) != 0 || opaqueFormat(format);
    uint32_t fx = uint32_t(flags) & kFxMask;
    layer.buffer = fx == kFxBufferQueue || fx == kFxBufferState;
    layer.width = uint32_t(std::max(w, 0));
    layer.height = uint32_t(std::max(h, 0));
    if (!layer.root && parent != nullptr) {
        layer.parent = parent->getHandle();
        // A buffer layer under a window's surface (a SurfaceView's) gets a
        // child surface of it (docs/decisions/0120), hidden until an
        // applied transaction shows it.
        uint64_t root = layer.buffer ? rootSurfaceOf(parent) : 0;
        if (root != 0 && __andruna_child_surface != nullptr) {
            id = __andruna_child_surface(root, std::max(layer.width, 1u),
                                         std::max(layer.height, 1u),
                                         layer.opaque ? kChildOpaque : 0);
            if (id == 0 || id > uint64_t(INT32_MAX)) {
                ALOGW("%s: no child surface of surface %llu", name.c_str(),
                      (unsigned long long)root);
                id = 0;
            }
            layer.surface = id;
            ALOGI("%s: child surface %llu of surface %llu, %dx%d", name.c_str(),
                  (unsigned long long)id, (unsigned long long)root, w, h);
        } else if (layer.buffer) {
            ALOGI("%s: no child surface (root %llu, host function %s)", name.c_str(),
                  (unsigned long long)root, __andruna_child_surface != nullptr ? "yes" : "no");
        }
    }
    // A layer without a compositor surface (0) has no buffers: a Surface
    // made from it is not valid.
    sp<SurfaceControl> sc =
            sp<SurfaceControl>::make(sp<SurfaceComposerClient>(), sp<BBinder>::make(),
                                     int32_t(id), name, uint32_t(w), uint32_t(h),
                                     android::PixelFormat(format), 0u, uint32_t(flags));
    noteControl(sc.get(), {uint32_t(w), uint32_t(h), uint32_t(format)});
    addLayer(sc, std::move(layer));
    return holdControl(sc);
}

// libgui's parcel layout of a SurfaceControl, with a null client binder:
// Andruna's controls have no SurfaceComposerClient.
void SurfaceControl_writeToParcel(JNIEnv* env, jclass, jlong ptr, jobject parcel) {
    Parcel* p = parcelOf(env, parcel);
    auto* sc = reinterpret_cast<SurfaceControl*>(ptr);
    if (p == nullptr || sc == nullptr) return;
    ControlInfo info = controlInfo(sc);
    p->writeStrongBinder(nullptr);
    p->writeStrongBinder(sc->getHandle());
    p->writeInt32(sc->getLayerId());
    p->writeUtf8AsUtf16(sc->getName());
    p->writeUint32(sc->getTransformHint());
    p->writeUint32(info.width);
    p->writeUint32(info.height);
    p->writeUint32(info.format);
}

jlong SurfaceControl_readFromParcel(JNIEnv* env, jclass, jobject parcel) {
    Parcel* p = parcelOf(env, parcel);
    if (p == nullptr) return 0;
    sp<IBinder> client, handle;
    int32_t layerId = 0;
    std::string name;
    uint32_t hint = 0, w = 0, h = 0, format = 0;
    if (p->readNullableStrongBinder(&client) != android::OK ||
        p->readNullableStrongBinder(&handle) != android::OK ||
        p->readInt32(&layerId) != android::OK || p->readUtf8FromUtf16(&name) != android::OK ||
        p->readUint32(&hint) != android::OK || p->readUint32(&w) != android::OK ||
        p->readUint32(&h) != android::OK || p->readUint32(&format) != android::OK) {
        ALOGE("malformed SurfaceControl parcel");
        return 0;
    }
    sp<SurfaceControl> sc = sp<SurfaceControl>::make(sp<SurfaceComposerClient>(), handle,
                                                     layerId, name, w, h,
                                                     android::PixelFormat(format), hint);
    noteControl(sc.get(), {w, h, format});
    // A control from another process naming a compositor surface is a
    // window's (the window service's relayout); one of this process's
    // own handles is the same layer.
    Layer layer;
    layer.root = layerId > 0;
    layer.surface = layerId > 0 ? uint64_t(layerId) : 0;
    layer.buffer = true;
    layer.width = w;
    layer.height = h;
    addLayer(sc, std::move(layer));
    return holdControl(sc);
}

jlong SurfaceControl_copy(JNIEnv*, jclass, jlong ptr) {
    if (ptr == 0) return 0;
    auto* from = reinterpret_cast<SurfaceControl*>(ptr);
    sp<SurfaceControl> sc = sp<SurfaceControl>::make(sp<SurfaceControl>::fromExisting(from));
    noteControl(sc.get(), controlInfo(from));
    retainLayer(sc.get());
    return holdControl(sc);
}

void releaseControl(SurfaceControl* sc) {
    if (sc == nullptr) return;
    releaseLayer(sc);
    if (sc->getStrongCount() == 1) {
        std::lock_guard<std::mutex> l(gControlsLock);
        gControls.erase(sc);
    }
    sc->decStrong(&gRefOwner);
}

jlong SurfaceControl_getFinalizer(JNIEnv*, jclass) {
    return reinterpret_cast<jlong>(&releaseControl);
}

void SurfaceControl_disconnect(JNIEnv*, jclass, jlong) {
    // Nothing is connected to a control here (libgui's disconnect would
    // make a BLASTBufferQueue to find its producer).
}

void SurfaceControl_updateDefaultBufferSize(JNIEnv*, jclass, jlong ptr, jint w, jint h) {
    if (auto* sc = reinterpret_cast<SurfaceControl*>(ptr)) {
        sc->updateDefaultBufferSize(uint32_t(w), uint32_t(h));
        {
            std::lock_guard<std::mutex> l(gControlsLock);
            auto it = gControls.find(sc);
            if (it != gControls.end()) {
                it->second.width = uint32_t(w);
                it->second.height = uint32_t(h);
            }
        }
        setLayerSize(sc, uint32_t(std::max(w, 0)), uint32_t(std::max(h, 0)));
    }
}

jlong SurfaceControl_getHandle(JNIEnv*, jclass, jlong ptr) {
    auto* sc = reinterpret_cast<SurfaceControl*>(ptr);
    return sc != nullptr ? reinterpret_cast<jlong>(sc->getHandle().get()) : 0;
}

jint SurfaceControl_getLayerId(JNIEnv*, jclass, jlong ptr) {
    auto* sc = reinterpret_cast<SurfaceControl*>(ptr);
    return sc != nullptr ? sc->getLayerId() : -1;
}

jstring SurfaceControl_getName(JNIEnv* env, jclass, jlong ptr) {
    auto* sc = reinterpret_cast<SurfaceControl*>(ptr);
    return sc != nullptr ? env->NewStringUTF(sc->getName().c_str()) : nullptr;
}

void SurfaceControl_setTransformHint(JNIEnv*, jclass, jlong ptr, jint hint) {
    if (auto* sc = reinterpret_cast<SurfaceControl*>(ptr)) sc->setTransformHint(uint32_t(hint));
}

jint SurfaceControl_getTransformHint(JNIEnv*, jclass, jlong ptr) {
    auto* sc = reinterpret_cast<SurfaceControl*>(ptr);
    return sc != nullptr ? jint(sc->getTransformHint()) : 0;
}

// Transactions: real libgui transactions, so the renderer can take them.
jlong Transaction_create(JNIEnv*, jclass) {
    return reinterpret_cast<jlong>(new Transaction);
}

void deleteTransaction(Transaction* t) {
    dropOps(t);
    delete t;
}

jlong Transaction_getFinalizer(JNIEnv*, jclass) {
    return reinterpret_cast<jlong>(&deleteTransaction);
}

void Transaction_apply(JNIEnv*, jclass, jlong t, jboolean sync, jboolean oneWay) {
    if (auto* tr = reinterpret_cast<Transaction*>(t)) {
        applyOps(tr);
        tr->apply(sync, oneWay);
    }
}

void Transaction_merge(JNIEnv*, jclass, jlong t, jlong other) {
    auto* a = reinterpret_cast<Transaction*>(t);
    auto* b = reinterpret_cast<Transaction*>(other);
    if (a != nullptr && b != nullptr) {
        mergeOps(a, b);
        a->merge(std::move(*b));
    }
}

void Transaction_clear(JNIEnv*, jclass, jlong t) {
    if (auto* tr = reinterpret_cast<Transaction*>(t)) {
        dropOps(tr);
        tr->clear();
    }
}

// The layer properties the compositor shows (docs/decisions/0120).
void Transaction_setPosition(JNIEnv*, jclass, jlong t, jlong sc, jfloat x, jfloat y) {
    LayerOp op{LayerOp::Position};
    op.f[0] = x;
    op.f[1] = y;
    recordOp(t, sc, std::move(op));
}

void Transaction_setLayer(JNIEnv*, jclass, jlong t, jlong sc, jint z) {
    LayerOp op{LayerOp::Z};
    op.i[0] = z;
    recordOp(t, sc, std::move(op));
}

void Transaction_setRelativeLayer(JNIEnv*, jclass, jlong t, jlong sc, jlong relativeTo,
                                  jint z) {
    LayerOp op{LayerOp::RelativeZ};
    op.i[0] = z;
    if (auto* r = reinterpret_cast<SurfaceControl*>(relativeTo)) op.other = r->getHandle();
    recordOp(t, sc, std::move(op));
}

void Transaction_setFlags(JNIEnv*, jclass, jlong t, jlong sc, jint flags, jint mask) {
    LayerOp op{LayerOp::Flags};
    op.i[0] = flags;
    op.i[1] = mask;
    recordOp(t, sc, std::move(op));
}

void Transaction_setAlpha(JNIEnv*, jclass, jlong t, jlong sc, jfloat alpha) {
    LayerOp op{LayerOp::Alpha};
    op.f[0] = alpha;
    recordOp(t, sc, std::move(op));
}

void Transaction_setMatrix(JNIEnv*, jclass, jlong t, jlong sc, jfloat dsdx, jfloat /*dtdx*/,
                           jfloat /*dtdy*/, jfloat dsdy) {
    LayerOp op{LayerOp::Matrix};
    op.f[0] = dsdx;
    op.f[1] = dsdy;
    recordOp(t, sc, std::move(op));
}

void Transaction_setWindowCrop(JNIEnv*, jclass, jlong t, jlong sc, jint l, jint top, jint r,
                               jint b) {
    LayerOp op{LayerOp::Crop};
    op.f[0] = float(l);
    op.f[1] = float(top);
    op.f[2] = float(r);
    op.f[3] = float(b);
    recordOp(t, sc, std::move(op));
}

void Transaction_setCrop(JNIEnv*, jclass, jlong t, jlong sc, jfloat l, jfloat top, jfloat r,
                         jfloat b) {
    LayerOp op{LayerOp::Crop};
    op.f[0] = l;
    op.f[1] = top;
    op.f[2] = r;
    op.f[3] = b;
    recordOp(t, sc, std::move(op));
}

void Transaction_addCommittedListener(JNIEnv* env, jclass, jlong t, jobject listener) {
    addListener(env, t, listener, Listener::Committed);
}

void Transaction_addWindowInfosReportedListener(JNIEnv* env, jclass, jlong t,
                                                jobject listener) {
    addListener(env, t, listener, Listener::WindowInfos);
}

void Transaction_reparent(JNIEnv*, jclass, jlong t, jlong sc, jlong newParent) {
    LayerOp op{LayerOp::Reparent};
    if (auto* p = reinterpret_cast<SurfaceControl*>(newParent)) op.other = p->getHandle();
    recordOp(t, sc, std::move(op));
}

jlong Transaction_getId(JNIEnv*, jclass, jlong t) {
    auto* tr = reinterpret_cast<Transaction*>(t);
    return tr != nullptr ? jlong(tr->getId()) : 0;
}

jlong Transaction_readFromParcel(JNIEnv* env, jclass, jobject parcel) {
    Parcel* p = parcelOf(env, parcel);
    if (p == nullptr) return 0;
    std::unique_ptr<Transaction> t = Transaction::createFromParcel(p);
    return reinterpret_cast<jlong>(t.release());
}

void Transaction_writeToParcel(JNIEnv* env, jclass, jlong t, jobject parcel) {
    Parcel* p = parcelOf(env, parcel);
    auto* tr = reinterpret_cast<Transaction*>(t);
    if (p != nullptr && tr != nullptr) tr->writeToParcel(p);
}

void Transaction_sanitize(JNIEnv*, jclass, jlong t, jint pid, jint uid) {
    if (auto* tr = reinterpret_cast<Transaction*>(t)) tr->sanitize(pid, uid);
}

const JNINativeMethod kSurfaceControlMethods[] = {
        {"nativeCreate",
         "(Landroid/view/SurfaceSession;Ljava/lang/String;IIIIJLandroid/os/Parcel;)J",
         (void*)SurfaceControl_create},
        {"nativeReadFromParcel", "(Landroid/os/Parcel;)J", (void*)SurfaceControl_readFromParcel},
        {"nativeWriteToParcel", "(JLandroid/os/Parcel;)V", (void*)SurfaceControl_writeToParcel},
        {"nativeCopyFromSurfaceControl", "(J)J", (void*)SurfaceControl_copy},
        {"nativeGetNativeSurfaceControlFinalizer", "()J", (void*)SurfaceControl_getFinalizer},
        {"nativeDisconnect", "(J)V", (void*)SurfaceControl_disconnect},
        {"nativeUpdateDefaultBufferSize", "(JII)V",
         (void*)SurfaceControl_updateDefaultBufferSize},
        {"nativeGetHandle", "(J)J", (void*)SurfaceControl_getHandle},
        {"nativeGetLayerId", "(J)I", (void*)SurfaceControl_getLayerId},
        {"nativeGetName", "(J)Ljava/lang/String;", (void*)SurfaceControl_getName},
        {"nativeSetTransformHint", "(JI)V", (void*)SurfaceControl_setTransformHint},
        {"nativeGetTransformHint", "(J)I", (void*)SurfaceControl_getTransformHint},
        {"nativeCreateTransaction", "()J", (void*)Transaction_create},
        {"nativeGetNativeTransactionFinalizer", "()J", (void*)Transaction_getFinalizer},
        {"nativeApplyTransaction", "(JZZ)V", (void*)Transaction_apply},
        {"nativeMergeTransaction", "(JJ)V", (void*)Transaction_merge},
        {"nativeClearTransaction", "(J)V", (void*)Transaction_clear},
        {"nativeGetTransactionId", "(J)J", (void*)Transaction_getId},
        {"nativeReadTransactionFromParcel", "(Landroid/os/Parcel;)J",
         (void*)Transaction_readFromParcel},
        {"nativeWriteTransactionToParcel", "(JLandroid/os/Parcel;)V",
         (void*)Transaction_writeToParcel},
        {"nativeSanitize", "(JII)V", (void*)Transaction_sanitize},
        {"nativeSetPosition", "(JJFF)V", (void*)Transaction_setPosition},
        {"nativeSetLayer", "(JJI)V", (void*)Transaction_setLayer},
        {"nativeSetRelativeLayer", "(JJJI)V", (void*)Transaction_setRelativeLayer},
        {"nativeSetFlags", "(JJII)V", (void*)Transaction_setFlags},
        {"nativeSetAlpha", "(JJF)V", (void*)Transaction_setAlpha},
        {"nativeSetMatrix", "(JJFFFF)V", (void*)Transaction_setMatrix},
        {"nativeSetWindowCrop", "(JJIIII)V", (void*)Transaction_setWindowCrop},
        {"nativeSetCrop", "(JJFFFF)V", (void*)Transaction_setCrop},
        {"nativeReparent", "(JJJ)V", (void*)Transaction_reparent},
        {"nativeAddTransactionCommittedListener",
         "(JLandroid/view/SurfaceControl$TransactionCommittedListener;)V",
         (void*)Transaction_addCommittedListener},
        {"nativeAddWindowInfosReportedListener", "(JLjava/lang/Runnable;)V",
         (void*)Transaction_addWindowInfosReportedListener},
};

// --- android.view.SurfaceSession ----------------------------------------------

// A session needs no connection: Andruna's controls have no client.
jlong SurfaceSession_create(JNIEnv*, jclass) {
    return reinterpret_cast<jlong>(new int(0));
}

void SurfaceSession_destroy(JNIEnv*, jclass, jlong ptr) {
    delete reinterpret_cast<int*>(ptr);
}

const JNINativeMethod kSurfaceSessionMethods[] = {
        {"nativeCreate", "()J", (void*)SurfaceSession_create},
        {"nativeDestroy", "(J)V", (void*)SurfaceSession_destroy},
};

// --- android.graphics.BLASTBufferQueue ----------------------------------------

jlong Bbq_create(JNIEnv* env, jclass, jstring jname, jboolean) {
    auto* q = new Bbq;
    if (jname != nullptr) {
        const char* s = env->GetStringUTFChars(jname, nullptr);
        if (s != nullptr) {
            q->name = s;
            env->ReleaseStringUTFChars(jname, s);
        }
    }
    return reinterpret_cast<jlong>(q);
}

void Bbq_destroy(JNIEnv*, jclass, jlong ptr) {
    // The CPU's connection ends with the queue, as on Android. The window
    // stays (gWindows): the next activity's draws into the same compositor
    // surface, and EGL gets it only when no CPU buffer holds it.
    if (uint64_t id = bbqSurfaceId(ptr); id != 0) {
        const CpuDrawing& d = cpuDrawing();
        std::lock_guard<std::mutex> l(gWindowsLock);
        auto it = gWindows.find(id);
        if (it != gWindows.end() && d.disconnect != nullptr) d.disconnect(it->second);
    }
    delete reinterpret_cast<Bbq*>(ptr);
}

void Bbq_update(JNIEnv*, jclass, jlong ptr, jlong sc, jlong w, jlong h, jint) {
    auto* q = reinterpret_cast<Bbq*>(ptr);
    if (q == nullptr) return;
    auto* control = reinterpret_cast<SurfaceControl*>(sc);
    {
        std::lock_guard<std::mutex> l(q->lock);
        q->sc = sp<SurfaceControl>::fromExisting(control);
    }
    // The buffer size a child surface's producer renders at.
    if (control != nullptr && w > 0 && h > 0) setLayerSize(control, uint32_t(w), uint32_t(h));
}

jobject Bbq_getSurface(JNIEnv* env, jclass, jlong ptr, jboolean) {
    ANativeWindow* w = acquireWindow(bbqSurfaceId(ptr));
    // Without the compositor's surface, an invalid Surface: the window lays
    // out and does not draw.
    jobject s = env->NewObject(gJava.surface, gJava.surfaceCtor, reinterpret_cast<jlong>(w));
    if (s == nullptr) releaseWindow(reinterpret_cast<jlong>(w));
    return s;
}

jboolean Bbq_isSameSurfaceControl(JNIEnv*, jclass, jlong ptr, jlong scPtr) {
    auto* q = reinterpret_cast<Bbq*>(ptr);
    auto* sc = reinterpret_cast<SurfaceControl*>(scPtr);
    if (q == nullptr || sc == nullptr) return JNI_FALSE;
    std::lock_guard<std::mutex> l(q->lock);
    return SurfaceControl::isSameSurface(q->sc, sp<SurfaceControl>::fromExisting(sc)) ? JNI_TRUE
                                                                                      : JNI_FALSE;
}

// No frame can be held back for a transaction: the swap chain presents it.
jboolean Bbq_syncNextTransaction(JNIEnv*, jclass, jlong, jobject, jboolean) {
    return JNI_FALSE;
}

void Bbq_mergeWithNextTransaction(JNIEnv*, jclass, jlong, jlong t, jlong) {
    // Applied now: the window's frame is presented by its swap chain, with
    // no transaction to carry this one (a SurfaceView's position from the
    // render thread).
    if (auto* tr = reinterpret_cast<Transaction*>(t)) {
        applyOps(tr);
        tr->apply();
    }
}

jobject Bbq_gatherPendingTransactions(JNIEnv* env, jclass, jlong, jlong) {
    return env->NewObject(gJava.transaction, gJava.transactionCtor,
                          reinterpret_cast<jlong>(new Transaction));
}

jlong Bbq_getLastAcquiredFrameNum(JNIEnv*, jclass, jlong) {
    return 0;
}

const JNINativeMethod kBbqMethods[] = {
        {"nativeCreate", "(Ljava/lang/String;Z)J", (void*)Bbq_create},
        {"nativeDestroy", "(J)V", (void*)Bbq_destroy},
        {"nativeUpdate", "(JJJJI)V", (void*)Bbq_update},
        {"nativeGetSurface", "(JZ)Landroid/view/Surface;", (void*)Bbq_getSurface},
        {"nativeIsSameSurfaceControl", "(JJ)Z", (void*)Bbq_isSameSurfaceControl},
        {"nativeSyncNextTransaction", "(JLjava/util/function/Consumer;Z)Z",
         (void*)Bbq_syncNextTransaction},
        {"nativeMergeWithNextTransaction", "(JJJ)V", (void*)Bbq_mergeWithNextTransaction},
        {"nativeGatherPendingTransactions", "(JJ)Landroid/view/SurfaceControl$Transaction;",
         (void*)Bbq_gatherPendingTransactions},
        {"nativeGetLastAcquiredFrameNum", "(J)J", (void*)Bbq_getLastAcquiredFrameNum},
};

// --- defaults for the other native methods --------------------------------------

struct Default {
    std::string what;  // class.method(signature)
    std::atomic<bool> reported{false};
};

constexpr size_t kMaxDefaults = 384;
std::array<Default, kMaxDefaults> gDefaults;
size_t gDefaultCount;

void reportDefault(size_t i) {
    if (!gDefaults[i].reported.exchange(true)) {
        ALOGW("%s: not implemented (no SurfaceFlinger); answered with the default",
              gDefaults[i].what.c_str());
    }
}

// The arguments are not read, so one function per return register serves
// every signature (the caller passes them as the method's descriptor says).
template <size_t N>
jlong defaultInt(JNIEnv*, jobject) {
    reportDefault(N);
    return 0;
}
template <size_t N>
jfloat defaultFloat(JNIEnv*, jobject) {
    reportDefault(N);
    return 0;
}
template <size_t N>
jdouble defaultDouble(JNIEnv*, jobject) {
    reportDefault(N);
    return 0;
}

template <size_t... I>
constexpr std::array<void*, sizeof...(I)> intDefaults(std::index_sequence<I...>) {
    return {{reinterpret_cast<void*>(&defaultInt<I>)...}};
}
template <size_t... I>
constexpr std::array<void*, sizeof...(I)> floatDefaults(std::index_sequence<I...>) {
    return {{reinterpret_cast<void*>(&defaultFloat<I>)...}};
}
template <size_t... I>
constexpr std::array<void*, sizeof...(I)> doubleDefaults(std::index_sequence<I...>) {
    return {{reinterpret_cast<void*>(&defaultDouble<I>)...}};
}

const auto kIntDefaults = intDefaults(std::make_index_sequence<kMaxDefaults>());
const auto kFloatDefaults = floatDefaults(std::make_index_sequence<kMaxDefaults>());
const auto kDoubleDefaults = doubleDefaults(std::make_index_sequence<kMaxDefaults>());

// The JNI descriptor of a class object (Class.getName form).
std::string descriptorOf(JNIEnv* env, jclass cls, jmethodID getName) {
    auto jn = static_cast<jstring>(env->CallObjectMethod(cls, getName));
    if (jn == nullptr) return "";
    const char* c = env->GetStringUTFChars(jn, nullptr);
    std::string n = c != nullptr ? c : "";
    if (c != nullptr) env->ReleaseStringUTFChars(jn, c);
    env->DeleteLocalRef(jn);
    static const std::map<std::string, std::string> kPrimitive = {
            {"void", "V"}, {"boolean", "Z"}, {"byte", "B"},  {"char", "C"},  {"short", "S"},
            {"int", "I"},  {"long", "J"},    {"float", "F"}, {"double", "D"}};
    if (auto it = kPrimitive.find(n); it != kPrimitive.end()) return it->second;
    for (char& ch : n) {
        if (ch == '.') ch = '/';
    }
    return n[0] == '[' ? n : "L" + n + ";";
}

// Registers the defaults for every native method of `className` that
// `own` does not register. Returns the number registered.
int registerDefaults(JNIEnv* env, const char* className, const JNINativeMethod* own,
                     size_t ownCount) {
    jclass cls = env->FindClass(className);
    if (cls == nullptr) {
        env->ExceptionClear();
        return 0;
    }
    jclass classClass = env->FindClass("java/lang/Class");
    jclass methodClass = env->FindClass("java/lang/reflect/Method");
    jmethodID getDeclaredMethods =
            env->GetMethodID(classClass, "getDeclaredMethods", "()[Ljava/lang/reflect/Method;");
    jmethodID className_ = env->GetMethodID(classClass, "getName", "()Ljava/lang/String;");
    jmethodID getModifiers = env->GetMethodID(methodClass, "getModifiers", "()I");
    jmethodID methodName = env->GetMethodID(methodClass, "getName", "()Ljava/lang/String;");
    jmethodID getParameterTypes =
            env->GetMethodID(methodClass, "getParameterTypes", "()[Ljava/lang/Class;");
    jmethodID getReturnType = env->GetMethodID(methodClass, "getReturnType", "()Ljava/lang/Class;");
    auto methods = static_cast<jobjectArray>(env->CallObjectMethod(cls, getDeclaredMethods));
    if (env->ExceptionCheck() || methods == nullptr) {
        env->ExceptionClear();
        ALOGW("%s: its methods cannot be listed; no defaults", className);
        return 0;
    }
    std::set<std::pair<std::string, std::string>> mine;
    for (size_t i = 0; i < ownCount; i++) mine.emplace(own[i].name, own[i].signature);
    int registered = 0;
    jsize n = env->GetArrayLength(methods);
    for (jsize i = 0; i < n; i++) {
        jobject m = env->GetObjectArrayElement(methods, i);
        if ((env->CallIntMethod(m, getModifiers) & kModifierNative) == 0) {
            env->DeleteLocalRef(m);
            continue;
        }
        auto jname = static_cast<jstring>(env->CallObjectMethod(m, methodName));
        const char* c = env->GetStringUTFChars(jname, nullptr);
        std::string name = c != nullptr ? c : "";
        if (c != nullptr) env->ReleaseStringUTFChars(jname, c);
        env->DeleteLocalRef(jname);
        std::string sig = "(";
        auto params = static_cast<jobjectArray>(env->CallObjectMethod(m, getParameterTypes));
        for (jsize k = 0; params != nullptr && k < env->GetArrayLength(params); k++) {
            auto p = static_cast<jclass>(env->GetObjectArrayElement(params, k));
            sig += descriptorOf(env, p, className_);
            env->DeleteLocalRef(p);
        }
        auto ret = static_cast<jclass>(env->CallObjectMethod(m, getReturnType));
        std::string r = descriptorOf(env, ret, className_);
        sig += ")" + r;
        env->DeleteLocalRef(ret);
        if (params != nullptr) env->DeleteLocalRef(params);
        env->DeleteLocalRef(m);
        if (env->ExceptionCheck()) {
            env->ExceptionClear();
            continue;
        }
        if (mine.count({name, sig}) != 0) continue;
        if (gDefaultCount >= kMaxDefaults) {
            ALOGE("%s.%s: no default left; it throws UnsatisfiedLinkError", className,
                  name.c_str());
            continue;
        }
        size_t idx = gDefaultCount;
        void* fn = r == "F" ? kFloatDefaults[idx] : r == "D" ? kDoubleDefaults[idx] : kIntDefaults[idx];
        JNINativeMethod one = {name.c_str(), sig.c_str(), fn};
        if (env->RegisterNatives(cls, &one, 1) != JNI_OK) {
            env->ExceptionClear();
            ALOGW("%s.%s%s: default not registered", className, name.c_str(), sig.c_str());
            continue;
        }
        gDefaults[idx].what = std::string(className) + "." + name + sig;
        gDefaultCount++;
        registered++;
    }
    env->DeleteLocalRef(methods);
    env->DeleteLocalRef(cls);
    return registered;
}

int registerClass(JNIEnv* env, const char* className, const JNINativeMethod* methods,
                  size_t count) {
    jclass cls = env->FindClass(className);
    if (cls == nullptr) {
        env->ExceptionClear();
        ALOGW("%s is not in the framework; its natives are not registered", className);
        return 0;
    }
    int r = env->RegisterNatives(cls, methods, jint(count));
    env->DeleteLocalRef(cls);
    if (r != JNI_OK) {
        ALOGE("%s: natives not registered", className);
        return -1;
    }
    int d = registerDefaults(env, className, methods, count);
    ALOGI("%s: %zu natives, %d defaults", className, count, d);
    return 0;
}

jclass globalClass(JNIEnv* env, const char* name) {
    jclass c = env->FindClass(name);
    if (c == nullptr) {
        env->ExceptionClear();
        return nullptr;
    }
    auto g = static_cast<jclass>(env->NewGlobalRef(c));
    env->DeleteLocalRef(c);
    return g;
}

}  // namespace

Parcel* andruna_view_parcel(JNIEnv* env, jobject parcel) {
    return parcelOf(env, parcel);
}

#define ANDRUNA_VIEW_EXPORT extern "C" __attribute__((visibility("default")))

ANDRUNA_VIEW_EXPORT int andruna_view_register(JNIEnv* env) {
    jclass parcel = env->FindClass("android/os/Parcel");
    if (parcel == nullptr) {
        env->ExceptionClear();
        return -1;
    }
    gJava.nativePtr = env->GetFieldID(parcel, "mNativePtr", "J");
    env->DeleteLocalRef(parcel);
    gJava.surface = globalClass(env, "android/view/Surface");
    gJava.transaction = globalClass(env, "android/view/SurfaceControl$Transaction");
    gJava.illegalArgument = globalClass(env, "java/lang/IllegalArgumentException");
    if (jclass rect = env->FindClass("android/graphics/Rect")) {
        gRect.left = env->GetFieldID(rect, "left", "I");
        gRect.top = env->GetFieldID(rect, "top", "I");
        gRect.right = env->GetFieldID(rect, "right", "I");
        gRect.bottom = env->GetFieldID(rect, "bottom", "I");
        env->DeleteLocalRef(rect);
    }
    if (env->ExceptionCheck()) {
        env->ExceptionClear();
        gRect.left = nullptr;
    }
    if (gJava.nativePtr == nullptr || gJava.surface == nullptr || gJava.transaction == nullptr ||
        gJava.illegalArgument == nullptr) {
        env->ExceptionClear();
        ALOGE("the framework's view classes are missing");
        return -1;
    }
    int r = 0;
    r |= registerClass(env, "android/view/Surface", kSurfaceMethods, std::size(kSurfaceMethods));
    r |= registerClass(env, "android/view/SurfaceControl", kSurfaceControlMethods,
                       std::size(kSurfaceControlMethods));
    r |= registerClass(env, "android/view/SurfaceSession", kSurfaceSessionMethods,
                       std::size(kSurfaceSessionMethods));
    r |= registerClass(env, "android/graphics/BLASTBufferQueue", kBbqMethods,
                       std::size(kBbqMethods));
    if (r != 0) return r;
    // Looking a constructor up initializes its class, and the static
    // initializers of Surface and SurfaceControl.Transaction call their
    // natives (the transaction finalizer): only after the registration.
    gJava.surfaceCtor = env->GetMethodID(gJava.surface, "<init>", "(J)V");
    if (jclass c = env->FindClass("android/view/SurfaceControl$TransactionCommittedListener")) {
        gListenerMethods.onTransactionCommitted =
                env->GetMethodID(c, "onTransactionCommitted", "()V");
        env->DeleteLocalRef(c);
    }
    if (jclass c = env->FindClass("java/lang/Runnable")) {
        gListenerMethods.run = env->GetMethodID(c, "run", "()V");
        env->DeleteLocalRef(c);
    }
    env->ExceptionClear();
    gJava.transactionCtor = env->GetMethodID(gJava.transaction, "<init>", "(J)V");
    if (gJava.surfaceCtor == nullptr || gJava.transactionCtor == nullptr) {
        env->ExceptionClear();
        ALOGE("Surface or SurfaceControl.Transaction cannot be initialized");
        return -1;
    }
    // Transactions applied anywhere in the process (HWUI's render thread
    // applies the ones merged into a frame) reach the layer tree.
    if (andruna_libgui_transaction_hooks != nullptr) {
        andruna_libgui_transaction_hooks(
                [](void* t) { applyOps(static_cast<Transaction*>(t)); },
                [](void* into, void* from) {
                    mergeOps(static_cast<Transaction*>(into), static_cast<Transaction*>(from));
                },
                [](void* t) { dropOps(static_cast<Transaction*>(t)); });
    } else {
        ALOGW("libgui has no transaction hooks: transactions HWUI applies are not seen");
    }
    // GL for Java code (GLSurfaceView, EGL14, GLES20): a class that cannot
    // be registered is logged and left out.
    andruna_opengl_register(env);
    andruna_image_buffers_register(env);
    return 0;
}

ANDRUNA_VIEW_EXPORT ANativeWindow* andruna_view_surface_window(JNIEnv* env, jobject surface) {
    if (surface == nullptr || gJava.surface == nullptr ||
        !env->IsInstanceOf(surface, gJava.surface)) {
        return nullptr;
    }
    static jfieldID nativeObject = env->GetFieldID(gJava.surface, "mNativeObject", "J");
    if (nativeObject == nullptr) {
        env->ExceptionClear();
        return nullptr;
    }
    auto* w = reinterpret_cast<ANativeWindow*>(env->GetLongField(surface, nativeObject));
    if (w != nullptr) w->common.incRef(&w->common);
    return w;
}

ANDRUNA_VIEW_EXPORT jobject andruna_view_surface_object(JNIEnv* env, ANativeWindow* window) {
    if (window == nullptr || gJava.surface == nullptr) return nullptr;
    window->common.incRef(&window->common);
    jobject s = env->NewObject(gJava.surface, gJava.surfaceCtor, reinterpret_cast<jlong>(window));
    if (s == nullptr) window->common.decRef(&window->common);
    return s;
}

// --- the NDK's ASurfaceControl and ASurfaceTransaction (docs/decisions/0121) ---
//
// libandroid.so forwards them here (aosp/guest/jni/libandroid_surface_control.cpp).
// An ASurfaceControl is a libgui SurfaceControl of this process's layer
// tree, as SurfaceControl.Builder makes one; an ASurfaceTransaction is a
// libgui Transaction whose setters are recorded as the Java ones are, so
// either kind of transaction may carry both (ASurfaceTransaction_fromJava).
//
// Buffers: a buffer layer gets its child surface of the window's
// compositor surface (ADR 0120) when its first buffer is applied, since the
// NDK names no size before. An applied buffer is copied into the child
// surface's window through the CPU (ANativeWindow_lock) at once, so it is
// free again when the transaction's callbacks run: no release fences (-1)
// and the release callback right after the commit.

// What the transaction callbacks get.
struct ASurfaceTransactionStats {
    int64_t latchTime;
    std::vector<sp<SurfaceControl>> controls;
};

namespace {

// The reference owner of the strong references the NDK's callers hold.
int gNdkOwner;

std::map<const Transaction*, NdkState> gNdk;  // under gOpsLock

int64_t monotonicNow() {
    timespec ts{};
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return int64_t(ts.tv_sec) * 1000000000 + ts.tv_nsec;
}

void releaseBuffer(NdkBuffer& b) {
    if (b.fence >= 0) close(b.fence);
    b.fence = -1;
    if (b.buffer != nullptr) AHardwareBuffer_release(b.buffer);
    b.buffer = nullptr;
}

NdkState takeNdk(const Transaction* t) {
    std::lock_guard<std::mutex> l(gOpsLock);
    auto it = gNdk.find(t);
    if (it == gNdk.end()) return {};
    NdkState s = std::move(it->second);
    gNdk.erase(it);
    return s;
}

void dropNdk(const Transaction* t) {
    NdkState s = takeNdk(t);
    for (NdkBuffer& b : s.buffers) releaseBuffer(b);
}

void mergeNdk(const Transaction* into, const Transaction* from) {
    NdkState s = takeNdk(from);
    std::lock_guard<std::mutex> l(gOpsLock);
    NdkState& dst = gNdk[into];
    for (NdkBuffer& b : s.buffers) dst.buffers.push_back(std::move(b));
    for (NdkCallback& c : s.callbacks) dst.callbacks.push_back(c);
    for (sp<SurfaceControl>& sc : s.controls) {
        if (std::find(dst.controls.begin(), dst.controls.end(), sc) == dst.controls.end()) {
            dst.controls.push_back(std::move(sc));
        }
    }
}

// The NDK state of transaction `t` (under gOpsLock), noting `sc` as one it
// changes.
NdkState& ndkLocked(const Transaction* t, SurfaceControl* sc) {
    NdkState& s = gNdk[t];
    if (sc != nullptr) {
        sp<SurfaceControl> ref = sp<SurfaceControl>::fromExisting(sc);
        if (std::find(s.controls.begin(), s.controls.end(), ref) == s.controls.end()) {
            s.controls.push_back(std::move(ref));
        }
    }
    return s;
}

int bytesPerPixel(int32_t format) {
    return format == AHARDWAREBUFFER_FORMAT_R5G6B5_UNORM ? 2 : 4;
}

// Copies `src` (locked) into window `w`; false when the formats differ in
// size per pixel.
bool copyInto(ANativeWindow* w, const AHardwareBuffer_Desc& d, const void* src) {
    ANativeWindow_Buffer out{};
    if (ANativeWindow_lock(w, &out, nullptr) != 0) return false;
    int bpp = bytesPerPixel(int32_t(d.format));
    bool same = bytesPerPixel(out.format) == bpp;
    if (same) {
        size_t row = size_t(std::min(uint32_t(out.width), d.width)) * bpp;
        uint32_t rows = std::min(uint32_t(out.height), d.height);
        for (uint32_t y = 0; y < rows; y++) {
            std::memcpy(static_cast<uint8_t*>(out.bits) + size_t(y) * out.stride * bpp,
                        static_cast<const uint8_t*>(src) + size_t(y) * d.stride * bpp, row);
        }
    }
    ANativeWindow_unlockAndPost(w);
    return same;
}

// Shows each buffer in its layer's child surface (made at the first one).
// True when a layer's surface or size changed.
bool presentNdkBuffers(NdkState& ndk) {
    bool changed = false;
    for (NdkBuffer& b : ndk.buffers) {
        if (b.buffer == nullptr) continue;
        AHardwareBuffer_Desc d{};
        AHardwareBuffer_describe(b.buffer, &d);
        if (d.format != AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM &&
            d.format != AHARDWAREBUFFER_FORMAT_R8G8B8X8_UNORM &&
            d.format != AHARDWAREBUFFER_FORMAT_R5G6B5_UNORM) {
            ALOGW("ASurfaceTransaction_setBuffer: format %u is not shown (RGBA_8888, RGBX_8888 "
                  "and RGB_565 are)",
                  d.format);
            releaseBuffer(b);
            continue;
        }
        uint64_t surface = 0;
        {
            std::lock_guard<std::mutex> l(gLayersLock);
            Layer* layer = layerLocked(keyOf(b.sc.get()));
            if (layer == nullptr || !layer->buffer) {
                releaseBuffer(b);
                continue;
            }
            if (layer->surface == 0) {
                const Layer* root = rootOfLocked(layer);
                uint64_t id = root != nullptr && __andruna_child_surface != nullptr
                        ? __andruna_child_surface(root->surface, d.width, d.height,
                                                  layer->opaque ? kChildOpaque : 0)
                        : 0;
                if (id == 0) {
                    ALOGW("%s: no child surface (not under a window's surface)",
                          b.sc->getName().c_str());
                    releaseBuffer(b);
                    continue;
                }
                ALOGI("%s: child surface %llu of surface %llu, %ux%u", b.sc->getName().c_str(),
                      (unsigned long long)id, (unsigned long long)root->surface, d.width,
                      d.height);
                layer->surface = id;
                changed = true;
            }
            if (layer->width != d.width || layer->height != d.height) {
                layer->width = d.width;
                layer->height = d.height;
                changed = true;
            }
            surface = layer->surface;
        }
        ANativeWindow* w = acquireWindow(surface);
        int fence = b.fence;
        b.fence = -1;  // the lock takes it
        void* src = nullptr;
        bool locked = false;
        if (w != nullptr &&
            ANativeWindow_setBuffersGeometry(w, int32_t(d.width), int32_t(d.height),
                                             int32_t(d.format)) == 0) {
            locked = AHardwareBuffer_lock(b.buffer, AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN, fence,
                                          nullptr, &src) == 0;
            fence = -1;
        }
        if (fence >= 0) close(fence);
        if (locked) {
            if (!copyInto(w, d, src)) {
                ALOGW("%s: the window's format differs from the buffer's (%u)",
                      b.sc->getName().c_str(), d.format);
            }
            AHardwareBuffer_unlock(b.buffer, nullptr);
        } else {
            ALOGW("%s: the buffer was not shown (window %p)", b.sc->getName().c_str(), w);
        }
        if (w != nullptr) w->common.decRef(&w->common);
        AHardwareBuffer_release(b.buffer);
        b.buffer = nullptr;
    }
    return changed;
}

// Calls an applied NDK transaction's callbacks and buffer releases on a
// thread of their own, as SurfaceFlinger's arrive on a Binder thread.
void completeNdk(NdkState ndk) {
    bool releases = std::any_of(ndk.buffers.begin(), ndk.buffers.end(),
                                [](const NdkBuffer& b) { return b.release != nullptr; });
    if (ndk.callbacks.empty() && !releases) return;
    std::thread([ndk = std::move(ndk)] {
        ASurfaceTransactionStats stats{monotonicNow(), ndk.controls};
        // OnCommit before OnComplete, as on Android.
        for (bool commit : {true, false}) {
            for (const NdkCallback& c : ndk.callbacks) {
                if (c.commit == commit) c.func(c.context, &stats);
            }
        }
        for (const NdkBuffer& b : ndk.buffers) {
            if (b.release != nullptr) b.release(b.releaseContext, -1);
        }
    }).detach();
}

SurfaceControl* toControl(ASurfaceControl* sc) {
    return reinterpret_cast<SurfaceControl*>(sc);
}

Transaction* toTransaction(ASurfaceTransaction* t) {
    return reinterpret_cast<Transaction*>(t);
}

// A layer of the NDK under `parent` (a layer's handle): a buffer layer
// without a surface until its first buffer, held by the caller.
ASurfaceControl* createNdkControl(const sp<IBinder>& parent, const char* debugName) {
    std::string name = debugName != nullptr ? debugName : "";
    sp<SurfaceControl> sc = sp<SurfaceControl>::make(
            sp<SurfaceComposerClient>(), sp<BBinder>::make(), 0, name, 0u, 0u,
            android::PixelFormat(AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM), 0u, kFxBufferState);
    noteControl(sc.get(), {0, 0, AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM});
    Layer layer;
    layer.parent = parent;
    layer.buffer = true;
    addLayer(sc, std::move(layer));
    sc->incStrong(&gNdkOwner);
    return reinterpret_cast<ASurfaceControl*>(sc.get());
}

void recordNdkOp(ASurfaceTransaction* t, ASurfaceControl* sc, LayerOp op) {
    Transaction* tr = toTransaction(t);
    SurfaceControl* control = toControl(sc);
    if (tr == nullptr || control == nullptr) return;
    op.layer = control->getHandle();
    std::lock_guard<std::mutex> l(gOpsLock);
    ndkLocked(tr, control);
    gOps[tr].push_back(std::move(op));
}

// Logs once per function that what it sets is not shown.
void notShown(const char* function) {
    static std::mutex lock;
    static std::set<std::string> logged;
    std::lock_guard<std::mutex> l(lock);
    if (logged.insert(function).second) {
        ALOGW("%s: not shown by Andruna's compositor (logged once)", function);
    }
}

}  // namespace

ANDRUNA_VIEW_EXPORT ASurfaceControl* ASurfaceControl_createFromWindow(ANativeWindow* parent,
                                                                      const char* name) {
    if (parent == nullptr) return nullptr;
    // The window is a compositor surface's (gWindows); its layer is the
    // window service's control of it (or a SurfaceView's child).
    uint64_t surface = 0;
    {
        std::lock_guard<std::mutex> l(gWindowsLock);
        for (auto& [id, w] : gWindows) {
            if (w == parent) surface = id;
        }
    }
    sp<IBinder> handle;
    if (surface != 0) {
        std::lock_guard<std::mutex> l(gLayersLock);
        for (auto& [key, layer] : gLayers) {
            if (layer.surface == surface && (handle == nullptr || layer.root)) {
                handle = layer.handle;
            }
        }
    }
    if (handle == nullptr) {
        ALOGW("ASurfaceControl_createFromWindow: the window is not a surface of this process's "
              "windows");
        return nullptr;
    }
    return createNdkControl(handle, name);
}

ANDRUNA_VIEW_EXPORT ASurfaceControl* ASurfaceControl_create(ASurfaceControl* parent,
                                                            const char* name) {
    SurfaceControl* p = toControl(parent);
    return p != nullptr ? createNdkControl(p->getHandle(), name) : nullptr;
}

ANDRUNA_VIEW_EXPORT void ASurfaceControl_acquire(ASurfaceControl* sc) {
    if (SurfaceControl* c = toControl(sc)) {
        retainLayer(c);
        c->incStrong(&gNdkOwner);
    }
}

ANDRUNA_VIEW_EXPORT void ASurfaceControl_release(ASurfaceControl* sc) {
    if (SurfaceControl* c = toControl(sc)) {
        releaseLayer(c);
        c->decStrong(&gNdkOwner);
    }
}

ANDRUNA_VIEW_EXPORT ASurfaceControl* ASurfaceControl_fromJava(JNIEnv* env, jobject object) {
    static jfieldID field = [env] {
        jclass c = env->FindClass("android/view/SurfaceControl");
        jfieldID f = c != nullptr ? env->GetFieldID(c, "mNativeObject", "J") : nullptr;
        env->ExceptionClear();
        return f;
    }();
    if (field == nullptr || object == nullptr) return nullptr;
    auto* sc = reinterpret_cast<ASurfaceControl*>(env->GetLongField(object, field));
    ASurfaceControl_acquire(sc);
    return sc;
}

ANDRUNA_VIEW_EXPORT ASurfaceTransaction* ASurfaceTransaction_create() {
    return reinterpret_cast<ASurfaceTransaction*>(new Transaction);
}

ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_delete(ASurfaceTransaction* t) {
    if (Transaction* tr = toTransaction(t)) deleteTransaction(tr);
}

ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_apply(ASurfaceTransaction* t) {
    if (Transaction* tr = toTransaction(t)) {
        applyOps(tr);
        tr->apply();
    }
}

ANDRUNA_VIEW_EXPORT ASurfaceTransaction* ASurfaceTransaction_fromJava(JNIEnv* env,
                                                                      jobject object) {
    static jfieldID field = [env] {
        jfieldID f = gJava.transaction != nullptr
                ? env->GetFieldID(gJava.transaction, "mNativeObject", "J")
                : nullptr;
        env->ExceptionClear();
        return f;
    }();
    if (field == nullptr || object == nullptr) return nullptr;
    return reinterpret_cast<ASurfaceTransaction*>(env->GetLongField(object, field));
}

ANDRUNA_VIEW_EXPORT int64_t ASurfaceTransactionStats_getLatchTime(ASurfaceTransactionStats* s) {
    return s != nullptr ? s->latchTime : -1;
}

// No present fence: the compositor reports no presentation time.
ANDRUNA_VIEW_EXPORT int ASurfaceTransactionStats_getPresentFenceFd(ASurfaceTransactionStats*) {
    return -1;
}

ANDRUNA_VIEW_EXPORT void ASurfaceTransactionStats_getASurfaceControls(
        ASurfaceTransactionStats* s, ASurfaceControl*** out, size_t* size) {
    if (s == nullptr || out == nullptr || size == nullptr) return;
    auto** controls = new ASurfaceControl*[s->controls.size()];
    for (size_t i = 0; i < s->controls.size(); i++) {
        controls[i] = reinterpret_cast<ASurfaceControl*>(s->controls[i].get());
    }
    *out = controls;
    *size = s->controls.size();
}

ANDRUNA_VIEW_EXPORT void ASurfaceTransactionStats_releaseASurfaceControls(
        ASurfaceControl** controls) {
    delete[] controls;
}

// The buffer was taken when the transaction was applied (it is copied).
ANDRUNA_VIEW_EXPORT int64_t ASurfaceTransactionStats_getAcquireTime(ASurfaceTransactionStats* s,
                                                                   ASurfaceControl*) {
    return s != nullptr ? s->latchTime : -1;
}

ANDRUNA_VIEW_EXPORT int ASurfaceTransactionStats_getPreviousReleaseFenceFd(
        ASurfaceTransactionStats*, ASurfaceControl*) {
    return -1;
}

ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setOnComplete(ASurfaceTransaction* t, void* context,
                                                           ASurfaceTransaction_OnComplete func) {
    Transaction* tr = toTransaction(t);
    if (tr == nullptr || func == nullptr) return;
    std::lock_guard<std::mutex> l(gOpsLock);
    ndkLocked(tr, nullptr).callbacks.push_back({false, context, func});
}

ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setOnCommit(ASurfaceTransaction* t, void* context,
                                                         ASurfaceTransaction_OnCommit func) {
    Transaction* tr = toTransaction(t);
    if (tr == nullptr || func == nullptr) return;
    std::lock_guard<std::mutex> l(gOpsLock);
    ndkLocked(tr, nullptr).callbacks.push_back({true, context, func});
}

ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_reparent(ASurfaceTransaction* t,
                                                      ASurfaceControl* sc,
                                                      ASurfaceControl* parent) {
    LayerOp op{LayerOp::Reparent};
    if (SurfaceControl* p = toControl(parent)) op.other = p->getHandle();
    recordNdkOp(t, sc, std::move(op));
}

ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setVisibility(
        ASurfaceTransaction* t, ASurfaceControl* sc, enum ASurfaceTransactionVisibility v) {
    LayerOp op{LayerOp::Flags};
    op.i[0] = v == ASURFACE_TRANSACTION_VISIBILITY_HIDE ? int32_t(kLayerHidden) : 0;
    op.i[1] = int32_t(kLayerHidden);
    recordNdkOp(t, sc, std::move(op));
}

ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setZOrder(ASurfaceTransaction* t,
                                                       ASurfaceControl* sc, int32_t z) {
    LayerOp op{LayerOp::Z};
    op.i[0] = z;
    recordNdkOp(t, sc, std::move(op));
}

ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setBufferWithRelease(
        ASurfaceTransaction* t, ASurfaceControl* sc, AHardwareBuffer* buffer, int fence,
        void* context, ASurfaceTransaction_OnBufferRelease release) {
    Transaction* tr = toTransaction(t);
    SurfaceControl* control = toControl(sc);
    if (tr == nullptr || control == nullptr) {
        if (fence >= 0) close(fence);
        return;
    }
    NdkBuffer b;
    b.sc = sp<SurfaceControl>::fromExisting(control);
    b.buffer = buffer;
    if (buffer != nullptr) AHardwareBuffer_acquire(buffer);
    b.fence = fence;
    b.releaseContext = context;
    b.release = release;
    std::lock_guard<std::mutex> l(gOpsLock);
    NdkState& s = ndkLocked(tr, control);
    // A later buffer of the same layer replaces an earlier one.
    for (NdkBuffer& old : s.buffers) {
        if (old.sc == b.sc) {
            releaseBuffer(old);
            old.sc = nullptr;
        }
    }
    s.buffers.erase(std::remove_if(s.buffers.begin(), s.buffers.end(),
                                   [](const NdkBuffer& x) { return x.sc == nullptr; }),
                    s.buffers.end());
    s.buffers.push_back(std::move(b));
}

ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setBuffer(ASurfaceTransaction* t,
                                                       ASurfaceControl* sc,
                                                       AHardwareBuffer* buffer, int fence) {
    ASurfaceTransaction_setBufferWithRelease(t, sc, buffer, fence, nullptr, nullptr);
}

ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setColor(ASurfaceTransaction*, ASurfaceControl*,
                                                      float, float, float, float,
                                                      enum ADataSpace) {
    notShown("ASurfaceTransaction_setColor");
}

ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setCrop(ASurfaceTransaction* t, ASurfaceControl* sc,
                                                     const ARect& crop) {
    LayerOp op{LayerOp::Crop};
    op.f[0] = float(crop.left);
    op.f[1] = float(crop.top);
    op.f[2] = float(crop.right);
    op.f[3] = float(crop.bottom);
    recordNdkOp(t, sc, std::move(op));
}

ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setPosition(ASurfaceTransaction* t,
                                                         ASurfaceControl* sc, int32_t x,
                                                         int32_t y) {
    LayerOp op{LayerOp::Position};
    op.f[0] = float(x);
    op.f[1] = float(y);
    recordNdkOp(t, sc, std::move(op));
}

ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setScale(ASurfaceTransaction* t,
                                                      ASurfaceControl* sc, float x, float y) {
    LayerOp op{LayerOp::Matrix};
    op.f[0] = x;
    op.f[1] = y;
    recordNdkOp(t, sc, std::move(op));
}

ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setBufferTransform(ASurfaceTransaction*,
                                                                ASurfaceControl*,
                                                                int32_t transform) {
    if (transform != 0) notShown("ASurfaceTransaction_setBufferTransform (a rotation or flip)");
}

// The source rectangle of the buffer shown in the destination rectangle of
// the parent: a crop, a scale and a position.
ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setGeometry(ASurfaceTransaction* t,
                                                         ASurfaceControl* sc,
                                                         const ARect& source,
                                                         const ARect& destination,
                                                         int32_t transform) {
    ASurfaceTransaction_setBufferTransform(t, sc, transform);
    int32_t sw = source.right - source.left, sh = source.bottom - source.top;
    int32_t dw = destination.right - destination.left, dh = destination.bottom - destination.top;
    ASurfaceTransaction_setCrop(t, sc, sw > 0 && sh > 0 ? source : ARect{0, 0, -1, -1});
    float sx = sw > 0 && dw > 0 ? float(dw) / float(sw) : 1.f;
    float sy = sh > 0 && dh > 0 ? float(dh) / float(sh) : 1.f;
    ASurfaceTransaction_setScale(t, sc, sx, sy);
    // The crop is in the layer's own space: the source's corner goes to
    // the destination's.
    LayerOp op{LayerOp::Position};
    op.f[0] = float(destination.left) - (sw > 0 ? float(source.left) * sx : 0.f);
    op.f[1] = float(destination.top) - (sh > 0 ? float(source.top) * sy : 0.f);
    recordNdkOp(t, sc, std::move(op));
}

ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setBufferTransparency(
        ASurfaceTransaction* t, ASurfaceControl* sc, enum ASurfaceTransactionTransparency v) {
    LayerOp op{LayerOp::Flags};
    op.i[0] = v == ASURFACE_TRANSACTION_TRANSPARENCY_OPAQUE ? int32_t(kLayerOpaque) : 0;
    op.i[1] = int32_t(kLayerOpaque);
    recordNdkOp(t, sc, std::move(op));
}

// The whole buffer is copied whatever changed in it.
ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setDamageRegion(ASurfaceTransaction*,
                                                             ASurfaceControl*, const ARect*,
                                                             uint32_t) {}

// Applied at once: the compositor shows a buffer at its next frame.
ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setDesiredPresentTime(ASurfaceTransaction*,
                                                                   int64_t) {}

ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setBufferAlpha(ASurfaceTransaction* t,
                                                            ASurfaceControl* sc, float alpha) {
    LayerOp op{LayerOp::Alpha};
    op.f[0] = alpha;
    recordNdkOp(t, sc, std::move(op));
}

// Buffers are shown as sRGB; HDR metadata and brightness are not used.
ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setBufferDataSpace(ASurfaceTransaction*,
                                                                ASurfaceControl*,
                                                                enum ADataSpace) {}

ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setHdrMetadata_smpte2086(
        ASurfaceTransaction*, ASurfaceControl*, struct AHdrMetadata_smpte2086*) {}

ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setHdrMetadata_cta861_3(
        ASurfaceTransaction*, ASurfaceControl*, struct AHdrMetadata_cta861_3*) {}

ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setExtendedRangeBrightness(ASurfaceTransaction*,
                                                                        ASurfaceControl*,
                                                                        float, float) {}

ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setDesiredHdrHeadroom(ASurfaceTransaction*,
                                                                   ASurfaceControl*, float) {}

// Frame rate hints: the compositor follows the display's refresh rate.
ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setFrameRate(ASurfaceTransaction*, ASurfaceControl*,
                                                          float, int8_t) {}

ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setFrameRateWithChangeStrategy(
        ASurfaceTransaction*, ASurfaceControl*, float, int8_t, int8_t) {}

ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_clearFrameRate(ASurfaceTransaction*,
                                                            ASurfaceControl*) {}

// Buffers are copied when applied, so none waits for an earlier one.
ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setEnableBackPressure(ASurfaceTransaction*,
                                                                   ASurfaceControl*, bool) {}

ANDRUNA_VIEW_EXPORT void ASurfaceTransaction_setFrameTimeline(ASurfaceTransaction*, AVsyncId) {}
