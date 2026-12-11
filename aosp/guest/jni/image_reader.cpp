// Andruna: android.media.ImageReader's natives on CPU image queues (ADR
// 0156; image_queue.h says what produces into them).
//
// AOSP's android_media_ImageReader.cpp consumes a BufferQueue through
// libgui's BufferItemConsumer and locks gralloc buffers for the planes.
// Here the reader's Surface is an andruna_image::Queue: images are CPU
// memory, acquired in order (acquireNextImage) up to maxImages at a time,
// their planes direct ByteBuffers over that memory:
//
// - YCbCr_420_888 (and PRIVATE, opaque): NV12 layout, a Y plane and the Cb
//   and Cr planes interleaved (pixel stride 2), as many Android cameras
//   lay out YUV_420_888;
// - BLOB (JPEG): one plane of the encoded bytes;
// - RGBA_8888, RGBX_8888, BGRA_8888, RGB_565: one plane, as locked by the
//   CPU producer.
//
// Detaching an image (ImageWriter's attach) and an image's HardwareBuffer
// need graphic buffers: detach fails and getHardwareBuffer is null.

#include <errno.h>
#include <jni.h>
#include <nativehelper/JNIHelp.h>
#include <stdarg.h>
#include <string.h>
#include <time.h>

#include <atomic>
#include <deque>
#include <mutex>
#include <vector>

#include <android/native_window.h>
#include <system/graphics.h>

#include "andruna_jni.h"
#include "camera_common.h"
#include "image_queue.h"

#undef LOG_TAG
#define LOG_TAG "AndrunaImageReader"
#define LOGW(...) __android_log_print(ANDROID_LOG_WARN, LOG_TAG, __VA_ARGS__)

namespace andruna_image {

namespace {

// HAL pixel formats (system/graphics.h).
constexpr int kRgba8888 = 1;
constexpr int kRgbx8888 = 2;
constexpr int kRgb565 = 4;
constexpr int kBgra8888 = 5;
constexpr int kBlob = 0x21;
constexpr int kPrivate = 0x22;
constexpr int kYcbcr420 = 0x23;

constexpr uint32_t kQueueMagic = 0x41495151;  // "AIQQ"

// ImageReader's acquire results.
constexpr int ACQUIRE_SUCCESS = 0;
constexpr int ACQUIRE_NO_BUFS = 1;
constexpr int ACQUIRE_MAX_IMAGES = 2;

int bytesPerPixel(int format) {
    switch (format) {
        case kRgba8888:
        case kRgbx8888:
        case kBgra8888:
            return 4;
        case kRgb565:
            return 2;
        default:
            return 0;
    }
}

int64_t monotonicNs() {
    timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return static_cast<int64_t>(ts.tv_sec) * 1000000000LL + ts.tv_nsec;
}

}  // namespace

struct Image {
    Queue* queue = nullptr;
    std::vector<uint8_t> data;
    int width = 0;
    int height = 0;
    int stride = 0;   // pixels per row (RGB formats), bytes per Y row (YUV)
    size_t used = 0;  // bytes of content
    int64_t timestamp = 0;
};

struct Queue : public ANativeWindow {
    uint32_t magic = kQueueMagic;
    std::atomic<int> refs{1};
    int w = 0, h = 0, format = 0, space = 0;
    uint64_t usage = 0;
    int maxImages = 1;

    std::mutex lock;
    std::deque<Image*> queued;
    std::vector<Image*> free;
    int acquired = 0;
    int total = 0;
    bool closed = false;
    jobject weakReader = nullptr;  // global ref, cleared when the reader closes
    // The native listener (AImageReader), called with its lock held.
    std::mutex listenerLock;
    void (*listener)(void*) = nullptr;
    void* listenerContext = nullptr;

    // The CPU producer's locked image and its settings.
    Image* locked = nullptr;
    int64_t nextTimestamp = NATIVE_WINDOW_TIMESTAMP_AUTO;

    Queue();
    ~Queue() {
        for (Image* i : queued) delete i;
        for (Image* i : free) delete i;
        delete locked;
    }

    void ref() { refs.fetch_add(1); }
    void unref() {
        if (refs.fetch_sub(1) == 1) delete this;
    }

    // An image to fill: a free one, a new one (at most maxImages + 2), or
    // the oldest one the consumer has not taken (its frame is dropped).
    Image* takeLocked() {
        if (!free.empty()) {
            Image* i = free.back();
            free.pop_back();
            return i;
        }
        if (total < maxImages + 2) {
            total++;
            Image* i = new Image();
            i->queue = this;
            return i;
        }
        if (!queued.empty()) {
            Image* i = queued.front();
            queued.pop_front();
            return i;
        }
        return nullptr;
    }

    // Queues `i` and tells the reader's listener.
    void postLocked(Image* i, std::unique_lock<std::mutex>& g) {
        queued.push_back(i);
        jobject weak = weakReader;
        if (weak == nullptr) {
            g.unlock();
            {
                std::lock_guard<std::mutex> l(listenerLock);
                if (listener != nullptr) listener(listenerContext);
            }
            g.lock();
            return;
        }
        JNIEnv* env = andruna_camera::threadEnv();
        if (env == nullptr) return;
        jobject local = env->NewLocalRef(weak);
        g.unlock();
        postEvent(env, local);
        env->DeleteLocalRef(local);
        g.lock();
    }

    static void postEvent(JNIEnv* env, jobject weak);
};

namespace {

struct ReaderFields {
    jclass reader = nullptr;
    jfieldID context = nullptr;
    jmethodID postEvent = nullptr;
    jfieldID buffer = nullptr;
    jfieldID timestamp = nullptr;
    jfieldID dataSpace = nullptr;
    jfieldID transform = nullptr;
    jfieldID scalingMode = nullptr;
    jclass plane = nullptr;
    jmethodID planeCtor = nullptr;
} gFields;

Queue* fromWindow(ANativeWindow* w) {
    return static_cast<Queue*>(w);
}
const Queue* fromWindow(const ANativeWindow* w) {
    return static_cast<const Queue*>(w);
}

void incRef(android_native_base_t* base) {
    fromWindow(reinterpret_cast<ANativeWindow*>(base))->ref();
}
void decRef(android_native_base_t* base) {
    fromWindow(reinterpret_cast<ANativeWindow*>(base))->unref();
}

int setSwapInterval(ANativeWindow*, int) {
    return 0;
}

void refuseBuffers() {
    static std::once_flag once;
    std::call_once(once, [] {
        LOGW("an ImageReader's Surface has CPU images only: a producer that needs graphic "
             "buffers (EGL, a decoder, a virtual display) cannot queue into it");
    });
}

int dequeueBuffer(ANativeWindow*, ANativeWindowBuffer**, int* fence) {
    if (fence != nullptr) *fence = -1;
    refuseBuffers();
    return -ENOSYS;
}
int dequeueBufferDeprecated(ANativeWindow*, ANativeWindowBuffer**) {
    refuseBuffers();
    return -ENOSYS;
}
int queueBuffer(ANativeWindow*, ANativeWindowBuffer*, int) {
    return -ENOSYS;
}
int bufferDeprecated(ANativeWindow*, ANativeWindowBuffer*) {
    return -ENOSYS;
}

int query(const ANativeWindow* window, int what, int* value) {
    const Queue* q = fromWindow(window);
    switch (what) {
        case NATIVE_WINDOW_WIDTH:
        case NATIVE_WINDOW_DEFAULT_WIDTH:
            *value = q->w;
            return 0;
        case NATIVE_WINDOW_HEIGHT:
        case NATIVE_WINDOW_DEFAULT_HEIGHT:
            *value = q->h;
            return 0;
        case NATIVE_WINDOW_FORMAT:
            *value = q->format;
            return 0;
        case NATIVE_WINDOW_DEFAULT_DATASPACE:
            *value = q->space;
            return 0;
        case NATIVE_WINDOW_CONSUMER_USAGE_BITS:
            *value = static_cast<int>(q->usage);
            return 0;
        case NATIVE_WINDOW_CONCRETE_TYPE:
            *value = NATIVE_WINDOW_SURFACE;
            return 0;
        case NATIVE_WINDOW_MIN_UNDEQUEUED_BUFFERS:
            *value = 1;
            return 0;
        case NATIVE_WINDOW_QUEUES_TO_WINDOW_COMPOSER:
        case NATIVE_WINDOW_TRANSFORM_HINT:
        case NATIVE_WINDOW_CONSUMER_RUNNING_BEHIND:
        case NATIVE_WINDOW_CONSUMER_IS_PROTECTED:
            *value = 0;
            return 0;
        case NATIVE_WINDOW_IS_VALID: {
            auto* mq = const_cast<Queue*>(q);
            std::lock_guard<std::mutex> g(mq->lock);
            *value = mq->closed ? 0 : 1;
            return 0;
        }
        default:
            return -EINVAL;
    }
}

int lock(Queue* q, ANativeWindow_Buffer* out, ARect* dirty) {
    const int bpp = bytesPerPixel(q->format);
    if (bpp == 0) return -EINVAL;  // not a format the CPU draws
    std::unique_lock<std::mutex> g(q->lock);
    if (q->closed) return -ENODEV;
    if (q->locked != nullptr) return -EINVAL;
    Image* i = q->takeLocked();
    if (i == nullptr) return -ENOBUFS;
    i->width = q->w;
    i->height = q->h;
    i->stride = q->w;
    i->used = static_cast<size_t>(q->w) * q->h * bpp;
    i->data.resize(i->used);
    q->locked = i;
    out->width = q->w;
    out->height = q->h;
    out->stride = q->w;
    out->format = q->format;
    out->bits = i->data.data();
    if (dirty != nullptr) {
        dirty->left = 0;
        dirty->top = 0;
        dirty->right = q->w;
        dirty->bottom = q->h;
    }
    return 0;
}

int unlockAndPost(Queue* q) {
    std::unique_lock<std::mutex> g(q->lock);
    Image* i = q->locked;
    if (i == nullptr) return -EINVAL;
    q->locked = nullptr;
    i->timestamp = q->nextTimestamp == NATIVE_WINDOW_TIMESTAMP_AUTO ? monotonicNs()
                                                                     : q->nextTimestamp;
    if (q->closed) {
        q->free.push_back(i);
        return -ENODEV;
    }
    q->postLocked(i, g);
    return 0;
}

int perform(ANativeWindow* window, int operation, ...) {
    Queue* q = fromWindow(window);
    va_list args;
    va_start(args, operation);
    int r = 0;
    switch (operation) {
        case NATIVE_WINDOW_LOCK: {
            auto* out = va_arg(args, ANativeWindow_Buffer*);
            auto* dirty = va_arg(args, ARect*);
            r = lock(q, out, dirty);
            break;
        }
        case NATIVE_WINDOW_UNLOCK_AND_POST:
            r = unlockAndPost(q);
            break;
        case NATIVE_WINDOW_SET_BUFFERS_TIMESTAMP: {
            int64_t ts = va_arg(args, int64_t);
            std::lock_guard<std::mutex> g(q->lock);
            q->nextTimestamp = ts;
            break;
        }
        case NATIVE_WINDOW_GET_CONSUMER_USAGE64: {
            auto* out = va_arg(args, uint64_t*);
            *out = q->usage;
            break;
        }
        // Accepted: they set what this queue does anyway (CPU images of the
        // reader's size and format) or what no consumer here reads.
        case NATIVE_WINDOW_API_CONNECT:
        case NATIVE_WINDOW_API_DISCONNECT:
        case NATIVE_WINDOW_CONNECT:
        case NATIVE_WINDOW_DISCONNECT:
        case NATIVE_WINDOW_SET_USAGE:
        case NATIVE_WINDOW_SET_USAGE64:
        case NATIVE_WINDOW_SET_CROP:
        case NATIVE_WINDOW_SET_BUFFER_COUNT:
        case NATIVE_WINDOW_SET_BUFFERS_GEOMETRY:
        case NATIVE_WINDOW_SET_BUFFERS_TRANSFORM:
        case NATIVE_WINDOW_SET_BUFFERS_DIMENSIONS:
        case NATIVE_WINDOW_SET_BUFFERS_USER_DIMENSIONS:
        case NATIVE_WINDOW_SET_BUFFERS_FORMAT:
        case NATIVE_WINDOW_SET_BUFFERS_DATASPACE:
        case NATIVE_WINDOW_SET_SCALING_MODE:
        case NATIVE_WINDOW_SET_SURFACE_DAMAGE:
        case NATIVE_WINDOW_SET_DEQUEUE_TIMEOUT:
        case NATIVE_WINDOW_SET_FRAME_RATE:
        case NATIVE_WINDOW_SET_AUTO_PREROTATION:
            break;
        default:
            r = -ENOENT;
            break;
    }
    va_end(args);
    return r;
}

}  // namespace

Queue::Queue() {
    common.incRef = incRef;
    common.decRef = decRef;
    ANativeWindow::setSwapInterval = andruna_image::setSwapInterval;
    ANativeWindow::dequeueBuffer_DEPRECATED = dequeueBufferDeprecated;
    ANativeWindow::lockBuffer_DEPRECATED = bufferDeprecated;
    ANativeWindow::queueBuffer_DEPRECATED = bufferDeprecated;
    ANativeWindow::query = andruna_image::query;
    ANativeWindow::perform = andruna_image::perform;
    ANativeWindow::cancelBuffer_DEPRECATED = bufferDeprecated;
    ANativeWindow::dequeueBuffer = andruna_image::dequeueBuffer;
    ANativeWindow::queueBuffer = andruna_image::queueBuffer;
    ANativeWindow::cancelBuffer = andruna_image::queueBuffer;
}

void Queue::postEvent(JNIEnv* env, jobject weak) {
    if (weak == nullptr || gFields.postEvent == nullptr) return;
    env->CallStaticVoidMethod(gFields.reader, gFields.postEvent, weak);
    if (env->ExceptionCheck()) env->ExceptionClear();
}

// Takes the oldest queued image for the consumer (an ImageReader result).
int acquireImage(Queue* q, Image** out) {
    {
        std::lock_guard<std::mutex> g(q->lock);
        if (q->acquired >= q->maxImages) return ACQUIRE_MAX_IMAGES;
        if (q->queued.empty()) return ACQUIRE_NO_BUFS;
        *out = q->queued.front();
        q->queued.pop_front();
        q->acquired++;
    }
    q->ref();
    return ACQUIRE_SUCCESS;
}

void releaseAcquired(Image* i) {
    Queue* q = i->queue;
    {
        std::lock_guard<std::mutex> g(q->lock);
        q->acquired--;
        q->free.push_back(i);
    }
    q->unref();  // the acquired image's reference
}

void closeQueue(Queue* q) {
    {
        std::lock_guard<std::mutex> g(q->lock);
        q->closed = true;
        for (Image* i : q->queued) q->free.push_back(i);
        q->queued.clear();
    }
    q->unref();
}

Queue* queueOf(ANativeWindow* w) {
    if (w == nullptr || w->common.magic != ANDROID_NATIVE_WINDOW_MAGIC ||
        w->common.incRef != incRef) {
        return nullptr;
    }
    Queue* q = fromWindow(w);
    return q->magic == kQueueMagic ? q : nullptr;
}

int width(const Queue* q) {
    return q->w;
}
int height(const Queue* q) {
    return q->h;
}
int halFormat(const Queue* q) {
    return q->format;
}
int dataspace(const Queue* q) {
    return q->space;
}

int postNv12(Queue* q, const uint8_t* nv12, int w, int h, int64_t timestampNs) {
    if ((q->format != kYcbcr420 && q->format != kPrivate) || w != q->w || h != q->h) {
        return -EINVAL;
    }
    std::unique_lock<std::mutex> g(q->lock);
    if (q->closed) return -ENODEV;
    Image* i = q->takeLocked();
    if (i == nullptr) return -ENOBUFS;
    i->width = w;
    i->height = h;
    i->stride = w;
    i->used = static_cast<size_t>(w) * h * 3 / 2;
    i->data.assign(nv12, nv12 + i->used);
    i->timestamp = timestampNs;
    q->postLocked(i, g);
    return 0;
}

int postBytes(Queue* q, const uint8_t* bytes, size_t size, int64_t timestampNs) {
    if (q->format != kBlob) return -EINVAL;
    std::unique_lock<std::mutex> g(q->lock);
    if (q->closed) return -ENODEV;
    Image* i = q->takeLocked();
    if (i == nullptr) return -ENOBUFS;
    i->width = q->w;
    i->height = q->h;
    i->stride = 0;
    i->used = size;
    i->data.assign(bytes, bytes + size);
    i->timestamp = timestampNs;
    q->postLocked(i, g);
    return 0;
}

}  // namespace andruna_image

// ---------------------------------------------------------------------
// The queues for native code (image_queue.h)

ANativeWindow* andruna_image_queue_create(int32_t width, int32_t height, int32_t hal_format,
                                          int32_t dataspace, uint64_t usage, int32_t max_images) {
    auto* q = new andruna_image::Queue();
    q->w = width;
    q->h = height;
    q->format = hal_format;
    q->space = dataspace;
    q->usage = usage;
    q->maxImages = max_images;
    return q;
}

void andruna_image_queue_close(ANativeWindow* queue) {
    andruna_image_queue_listen(queue, nullptr, nullptr);
    andruna_image::closeQueue(andruna_image::queueOf(queue));
}

void andruna_image_queue_listen(ANativeWindow* queue, void (*fn)(void*), void* context) {
    andruna_image::Queue* q = andruna_image::queueOf(queue);
    std::lock_guard<std::mutex> g(q->listenerLock);
    q->listener = fn;
    q->listenerContext = context;
}

void andruna_image_queue_set(ANativeWindow* queue, int32_t width, int32_t height,
                             int32_t hal_format, int32_t max_images) {
    andruna_image::Queue* q = andruna_image::queueOf(queue);
    std::lock_guard<std::mutex> g(q->lock);
    if (width > 0) q->w = width;
    if (height > 0) q->h = height;
    if (hal_format > 0) q->format = hal_format;
    if (max_images > 0) q->maxImages = max_images;
}

int32_t andruna_image_queue_acquire(ANativeWindow* queue, void** image, andruna_image_info* info) {
    andruna_image::Queue* q = andruna_image::queueOf(queue);
    andruna_image::Image* i = nullptr;
    const int r = andruna_image::acquireImage(q, &i);
    if (r != andruna_image::ACQUIRE_SUCCESS) return r;
    *image = i;
    info->width = i->width;
    info->height = i->height;
    info->stride = i->stride;
    info->format = q->format;
    info->dataspace = q->space;
    info->timestamp = i->timestamp;
    info->data = i->data.data();
    info->bytes = i->used;
    return 0;
}

void andruna_image_queue_release(void* image) {
    andruna_image::releaseAcquired(static_cast<andruna_image::Image*>(image));
}

int32_t andruna_image_queue_post_frame(ANativeWindow* window, const uint8_t* nv12, uint64_t bytes,
                                       int32_t stride, int32_t slice_height, int32_t x, int32_t y,
                                       int32_t w, int32_t h, int64_t timestamp_ns) {
    using namespace andruna_image;
    Queue* q = queueOf(window);
    if (q == nullptr || (q->format != kYcbcr420 && q->format != kPrivate)) return -EINVAL;
    // NV12 has one chroma sample for two pixels each way.
    x &= ~1;
    y &= ~1;
    w &= ~1;
    h &= ~1;
    if (x < 0 || y < 0 || w <= 0 || h <= 0 || x + w > stride || y + h > slice_height ||
        bytes < static_cast<uint64_t>(stride) * (slice_height + (y + h) / 2 - 1) + x + w) {
        return -EINVAL;
    }
    std::unique_lock<std::mutex> g(q->lock);
    if (q->closed) return -ENODEV;
    Image* i = q->takeLocked();
    if (i == nullptr) return -ENOBUFS;
    i->width = w;
    i->height = h;
    i->stride = w;
    i->used = static_cast<size_t>(w) * h * 3 / 2;
    i->data.resize(i->used);
    uint8_t* d = i->data.data();
    for (int32_t r = 0; r < h; ++r, d += w) {
        memcpy(d, nv12 + static_cast<size_t>(stride) * (y + r) + x, w);
    }
    const uint8_t* c = nv12 + static_cast<size_t>(stride) * slice_height;
    for (int32_t r = 0; r < h / 2; ++r, d += w) {
        memcpy(d, c + static_cast<size_t>(stride) * (y / 2 + r) + x, w);
    }
    i->timestamp = timestamp_ns;
    q->postLocked(i, g);
    return 0;
}

namespace {

using andruna_image::Image;
using andruna_image::Queue;
using andruna_image::gFields;
using andruna_image::ACQUIRE_SUCCESS;

Queue* readerQueue(JNIEnv* env, jobject thiz) {
    return reinterpret_cast<Queue*>(env->GetLongField(thiz, gFields.context));
}

Image* imageOf(JNIEnv* env, jobject image) {
    return reinterpret_cast<Image*>(env->GetLongField(image, gFields.buffer));
}

void classInit(JNIEnv* env, jclass clazz) {
    gFields.reader = static_cast<jclass>(env->NewGlobalRef(clazz));
    gFields.context = env->GetFieldID(clazz, "mNativeContext", "J");
    gFields.postEvent = env->GetStaticMethodID(clazz, "postEventFromNative",
                                               "(Ljava/lang/Object;)V");
    jclass image = env->FindClass("android/media/ImageReader$SurfaceImage");
    if (image != nullptr) {
        gFields.buffer = env->GetFieldID(image, "mNativeBuffer", "J");
        gFields.timestamp = env->GetFieldID(image, "mTimestamp", "J");
        gFields.dataSpace = env->GetFieldID(image, "mDataSpace", "I");
        gFields.transform = env->GetFieldID(image, "mTransform", "I");
        gFields.scalingMode = env->GetFieldID(image, "mScalingMode", "I");
        env->DeleteLocalRef(image);
    }
    jclass plane = env->FindClass("android/media/ImageReader$SurfaceImage$SurfacePlane");
    if (plane != nullptr) {
        gFields.plane = static_cast<jclass>(env->NewGlobalRef(plane));
        gFields.planeCtor = env->GetMethodID(
                plane, "<init>", "(Landroid/media/ImageReader$SurfaceImage;IILjava/nio/ByteBuffer;)V");
        env->DeleteLocalRef(plane);
    }
    if (env->ExceptionCheck() || gFields.context == nullptr || gFields.buffer == nullptr ||
        gFields.planeCtor == nullptr) {
        env->ExceptionClear();
        jniThrowRuntimeException(env, "android.media.ImageReader changed: no natives");
    }
}

void init(JNIEnv* env, jobject thiz, jobject weakThiz, jint width, jint height, jint maxImages,
          jlong usage, jint halFormat, jint dataSpace) {
    if (width <= 0 || height <= 0 || maxImages <= 0) {
        jniThrowException(env, "java/lang/IllegalArgumentException", "Invalid ImageReader size");
        return;
    }
    auto* q = new Queue();
    q->w = width;
    q->h = height;
    q->format = halFormat;
    q->space = dataSpace;
    q->usage = static_cast<uint64_t>(usage);
    q->maxImages = maxImages;
    q->weakReader = env->NewGlobalRef(weakThiz);
    env->SetLongField(thiz, gFields.context, reinterpret_cast<jlong>(q));
}

void close(JNIEnv* env, jobject thiz) {
    Queue* q = readerQueue(env, thiz);
    if (q == nullptr) return;
    env->SetLongField(thiz, gFields.context, 0);
    jobject weak;
    {
        std::lock_guard<std::mutex> g(q->lock);
        q->closed = true;
        weak = q->weakReader;
        q->weakReader = nullptr;
    }
    if (weak != nullptr) env->DeleteGlobalRef(weak);
    andruna_image::closeQueue(q);
}

void releaseImage(JNIEnv* env, jobject, jobject image) {
    Image* i = imageOf(env, image);
    if (i == nullptr) return;
    env->SetLongField(image, gFields.buffer, 0);
    andruna_image::releaseAcquired(i);
}

jint imageSetup(JNIEnv* env, jobject thiz, jobject image) {
    Queue* q = readerQueue(env, thiz);
    if (q == nullptr) {
        jniThrowException(env, "java/lang/IllegalStateException", "ImageReader is not initialized or was already closed");
        return -1;
    }
    Image* i = nullptr;
    const int r = andruna_image::acquireImage(q, &i);
    if (r != ACQUIRE_SUCCESS) return r;
    env->SetLongField(image, gFields.buffer, reinterpret_cast<jlong>(i));
    env->SetLongField(image, gFields.timestamp, static_cast<jlong>(i->timestamp));
    env->SetIntField(image, gFields.dataSpace, q->space);
    env->SetIntField(image, gFields.transform, 0);
    env->SetIntField(image, gFields.scalingMode, NATIVE_WINDOW_SCALING_MODE_FREEZE);
    return ACQUIRE_SUCCESS;
}

jobject getSurface(JNIEnv* env, jobject thiz) {
    Queue* q = readerQueue(env, thiz);
    if (q == nullptr) {
        jniThrowException(env, "java/lang/IllegalStateException", "ImageReader is not initialized or was already closed");
        return nullptr;
    }
    jobject s = andruna_camera::surfaceObject(env, q);
    if (s == nullptr && !env->ExceptionCheck()) {
        jniThrowRuntimeException(env, "ImageReader: no Surface");
    }
    return s;
}

jint detachImage(JNIEnv* env, jobject, jobject, jboolean throwIseOnly) {
    // An image moves to an ImageWriter as a graphic buffer; these images
    // are CPU memory.
    if (throwIseOnly) {
        jniThrowException(env, "java/lang/IllegalStateException",
                          "nativeDetachImage failed for image!!!");
    } else {
        jniThrowRuntimeException(env, "nativeDetachImage failed for image!!!");
    }
    return -ENOSYS;
}

void discardFreeBuffers(JNIEnv* env, jobject thiz) {
    Queue* q = readerQueue(env, thiz);
    if (q == nullptr) return;
    std::lock_guard<std::mutex> g(q->lock);
    for (Image* i : q->free) delete i;
    q->total -= static_cast<int>(q->free.size());
    q->free.clear();
}

jobjectArray createImagePlanes(JNIEnv* env, jclass, jint, jobject, jint, jint, jint, jint, jint,
                               jint) {
    jniThrowException(env, "java/lang/UnsupportedOperationException",
                      "Image planes of a GraphicBuffer are not supported");
    return nullptr;
}

void unlockGraphicBuffer(JNIEnv*, jclass, jobject) {}

jobject plane(JNIEnv* env, jobject image, int rowStride, int pixelStride, uint8_t* data,
              size_t size) {
    jobject buffer = env->NewDirectByteBuffer(data, static_cast<jlong>(size));
    if (buffer == nullptr) return nullptr;
    jobject p = env->NewObject(gFields.plane, gFields.planeCtor, image, rowStride, pixelStride,
                               buffer);
    env->DeleteLocalRef(buffer);
    return p;
}

jobjectArray createPlanes(JNIEnv* env, jobject image, jint numPlanes, jint, jlong) {
    Image* i = imageOf(env, image);
    if (i == nullptr) {
        jniThrowException(env, "java/lang/IllegalStateException", "Image was released");
        return nullptr;
    }
    const int format = i->queue->format;
    const int w = i->width, h = i->height;
    jobjectArray planes = env->NewObjectArray(numPlanes, gFields.plane, nullptr);
    if (planes == nullptr) return nullptr;
    uint8_t* d = i->data.data();
    std::vector<jobject> made;
    if (format == andruna_image::kYcbcr420 && numPlanes == 3) {
        const size_t ySize = static_cast<size_t>(w) * h;
        const size_t cSize = static_cast<size_t>(w) * (h / 2);
        made.push_back(plane(env, image, w, 1, d, ySize));
        made.push_back(plane(env, image, w, 2, d + ySize, cSize - 1));
        made.push_back(plane(env, image, w, 2, d + ySize + 1, cSize - 1));
    } else if (format == andruna_image::kBlob && numPlanes == 1) {
        made.push_back(plane(env, image, 0, 0, d, i->used));
    } else if (andruna_image::bytesPerPixel(format) != 0 && numPlanes == 1) {
        const int bpp = andruna_image::bytesPerPixel(format);
        made.push_back(plane(env, image, i->stride * bpp, bpp, d, i->used));
    } else {
        jniThrowExceptionFmt(env, "java/lang/UnsupportedOperationException",
                             "Planes of format 0x%x are not supported", format);
        return nullptr;
    }
    for (size_t k = 0; k < made.size(); k++) {
        if (made[k] == nullptr) return nullptr;
        env->SetObjectArrayElement(planes, static_cast<jsize>(k), made[k]);
        env->DeleteLocalRef(made[k]);
    }
    return planes;
}

jint imageWidth(JNIEnv* env, jobject image) {
    Image* i = imageOf(env, image);
    return i == nullptr ? 0 : i->width;
}

jint imageHeight(JNIEnv* env, jobject image) {
    Image* i = imageOf(env, image);
    return i == nullptr ? 0 : i->height;
}

jint imageFormat(JNIEnv*, jobject, jint readerFormat) {
    // Every image of a queue has the reader's format.
    return readerFormat;
}

jint fenceFd(JNIEnv*, jobject) {
    return -1;
}

jobject hardwareBuffer(JNIEnv*, jobject) {
    // CPU images have no HardwareBuffer.
    return nullptr;
}

const JNINativeMethod kReader[] = {
        {"nativeClassInit", "()V", reinterpret_cast<void*>(classInit)},
        {"nativeInit", "(Ljava/lang/Object;IIIJII)V", reinterpret_cast<void*>(init)},
        {"nativeClose", "()V", reinterpret_cast<void*>(close)},
        {"nativeReleaseImage", "(Landroid/media/Image;)V", reinterpret_cast<void*>(releaseImage)},
        {"nativeImageSetup", "(Landroid/media/Image;)I", reinterpret_cast<void*>(imageSetup)},
        {"nativeGetSurface", "()Landroid/view/Surface;", reinterpret_cast<void*>(getSurface)},
        {"nativeDetachImage", "(Landroid/media/Image;Z)I", reinterpret_cast<void*>(detachImage)},
        {"nativeCreateImagePlanes",
         "(ILandroid/graphics/GraphicBuffer;IIIIII)[Landroid/media/ImageReader$ImagePlane;",
         reinterpret_cast<void*>(createImagePlanes)},
        {"nativeUnlockGraphicBuffer", "(Landroid/graphics/GraphicBuffer;)V",
         reinterpret_cast<void*>(unlockGraphicBuffer)},
        {"nativeDiscardFreeBuffers", "()V", reinterpret_cast<void*>(discardFreeBuffers)},
};

const JNINativeMethod kImage[] = {
        {"nativeCreatePlanes", "(IIJ)[Landroid/media/ImageReader$SurfaceImage$SurfacePlane;",
         reinterpret_cast<void*>(createPlanes)},
        {"nativeGetWidth", "()I", reinterpret_cast<void*>(imageWidth)},
        {"nativeGetHeight", "()I", reinterpret_cast<void*>(imageHeight)},
        {"nativeGetFormat", "(I)I", reinterpret_cast<void*>(imageFormat)},
        {"nativeGetFenceFd", "()I", reinterpret_cast<void*>(fenceFd)},
        {"nativeGetHardwareBuffer", "()Landroid/hardware/HardwareBuffer;",
         reinterpret_cast<void*>(hardwareBuffer)},
};

// android.media.PublicFormatUtils: the public ImageFormat / PixelFormat
// values and the HAL format and dataspace pairs (AOSP has these in libui,
// which libandroid_runtime does not link here). Public values the HAL
// shares map one to one.
constexpr int kJpegR = 0x1005;            // ImageFormat.JPEG_R
constexpr int kHeicUltraHdr = 0x1006;     // ImageFormat.HEIC_ULTRAHDR
constexpr int kRawDepth = 0x1002;         // RAW_DEPTH (hidden)
constexpr int kRawDepth10 = 0x1003;       // RAW_DEPTH10 (hidden)
constexpr int kDepthPointCloud = 0x101;   // ImageFormat.DEPTH_POINT_CLOUD
constexpr int kDepth16 = 0x44363159;      // ImageFormat.DEPTH16
constexpr int kDepthJpeg = 0x69656963;    // ImageFormat.DEPTH_JPEG
constexpr int kHeic = 0x48454946;         // ImageFormat.HEIC
constexpr int kJpeg = 0x100;              // ImageFormat.JPEG
constexpr int kY16 = 0x20363159;          // Y16 (hidden), HAL_PIXEL_FORMAT_Y16
constexpr int kDataspaceJpegR = 4101;     // Dataspace.JPEG_R
constexpr int kDataspaceHeifUltraHdr = 4102;  // Dataspace.HEIF_ULTRAHDR

jint halFormatOf(JNIEnv*, jclass, jint f) {
    switch (f) {
        case kJpeg:
        case kDepthPointCloud:
        case kDepthJpeg:
        case kHeic:
        case kHeicUltraHdr:
        case kJpegR:
            return HAL_PIXEL_FORMAT_BLOB;
        case kDepth16:
            return HAL_PIXEL_FORMAT_Y16;
        case 0x20:  // RAW_SENSOR
        case kRawDepth:
            return HAL_PIXEL_FORMAT_RAW16;
        case kRawDepth10:
            return HAL_PIXEL_FORMAT_RAW10;
        default:
            return f;
    }
}

jint halDataspaceOf(JNIEnv*, jclass, jint f) {
    switch (f) {
        case kJpeg:
        case 0x23:        // YUV_420_888
        case 0x11:        // NV21
        case 0x32315659:  // YV12
            return HAL_DATASPACE_V0_JFIF;
        case kDepthPointCloud:
        case kDepth16:
        case kRawDepth:
        case kRawDepth10:
            return HAL_DATASPACE_DEPTH;
        case 0x20:  // RAW_SENSOR
        case 0x24:  // RAW_PRIVATE
        case 0x25:  // RAW10
        case 0x26:  // RAW12
            return HAL_DATASPACE_ARBITRARY;
        case kDepthJpeg:
            return HAL_DATASPACE_DYNAMIC_DEPTH;
        case kHeic:
            return HAL_DATASPACE_HEIF;
        case kHeicUltraHdr:
            return kDataspaceHeifUltraHdr;
        case kJpegR:
            return kDataspaceJpegR;
        default:
            return HAL_DATASPACE_UNKNOWN;
    }
}

jint publicFormatOf(JNIEnv*, jclass, jint format, jint ds) {
    switch (format) {
        case HAL_PIXEL_FORMAT_RAW10:
            return ds == HAL_DATASPACE_DEPTH ? kRawDepth10 : 0x25;
        case HAL_PIXEL_FORMAT_RAW16:
            return ds == HAL_DATASPACE_DEPTH ? kRawDepth : 0x20;
        case HAL_PIXEL_FORMAT_Y16:
            return ds == HAL_DATASPACE_DEPTH ? kDepth16 : kY16;
        case HAL_PIXEL_FORMAT_BLOB:
            switch (ds) {
                case HAL_DATASPACE_DEPTH: return kDepthPointCloud;
                case HAL_DATASPACE_HEIF: return kHeic;
                case HAL_DATASPACE_DYNAMIC_DEPTH: return kDepthJpeg;
                case kDataspaceJpegR: return kJpegR;
                case kDataspaceHeifUltraHdr: return kHeicUltraHdr;
                default: return kJpeg;
            }
        case HAL_PIXEL_FORMAT_RGBA_8888:
        case HAL_PIXEL_FORMAT_RGBX_8888:
        case HAL_PIXEL_FORMAT_RGBA_FP16:
        case HAL_PIXEL_FORMAT_RGBA_1010102:
        case HAL_PIXEL_FORMAT_RGB_888:
        case HAL_PIXEL_FORMAT_RGB_565:
        case HAL_PIXEL_FORMAT_Y8:
        case HAL_PIXEL_FORMAT_RAW12:
        case 0x2C:  // RAW14
        case HAL_PIXEL_FORMAT_YCbCr_420_888:
        case HAL_PIXEL_FORMAT_YV12:
        case HAL_PIXEL_FORMAT_YCBCR_P010:
        case HAL_PIXEL_FORMAT_RAW_OPAQUE:
        case HAL_PIXEL_FORMAT_YCbCr_422_SP:
        case HAL_PIXEL_FORMAT_YCrCb_420_SP:
        case HAL_PIXEL_FORMAT_YCbCr_422_I:
        case HAL_PIXEL_FORMAT_IMPLEMENTATION_DEFINED:
            return format;
        default:
            return 0;  // UNKNOWN (also BGRA_8888, not public)
    }
}

const JNINativeMethod kFormats[] = {
    {"nativeGetHalFormat", "(I)I", reinterpret_cast<void*>(halFormatOf)},
    {"nativeGetHalDataspace", "(I)I", reinterpret_cast<void*>(halDataspaceOf)},
    {"nativeGetPublicFormat", "(II)I", reinterpret_cast<void*>(publicFormatOf)},
};

}  // namespace

int register_andruna_image_reader(JNIEnv* env) {
    andrunaRegisterNatives(env, "android/media/PublicFormatUtils", kFormats,
                           sizeof(kFormats) / sizeof(kFormats[0]));
    andrunaRegisterNatives(env, "android/media/ImageReader", kReader,
                           sizeof(kReader) / sizeof(kReader[0]));
    andrunaRegisterNatives(env, "android/media/ImageReader$SurfaceImage", kImage,
                           sizeof(kImage) / sizeof(kImage[0]));
    return 0;
}
