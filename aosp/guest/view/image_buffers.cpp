// The natives of android.hardware.HardwareBuffer,
// android.graphics.GraphicBuffer, android.media.ImageReader and
// android.media.ImageWriter: the framework's own JNI sources
// (frameworks/base/core/jni) on libgui's buffer queues and Andruna's gralloc,
// built into libandruna_view.so in the hwui stage, which has both
// (docs/decisions/0278). On Android they are part of libandroid_runtime.
//
// This file defines what those sources take from the rest of
// libandroid_runtime (Surface and Parcel objects), registers them, exports
// the NDK's HardwareBuffer conversions for libandroid.so, queues the pictures
// of the camera and the decoders (andruna_pictures.h) and has the consumer of
// the NDK's AImageReader (andruna_images.h).

#include <android/hardware_buffer.h>
#include <android_runtime/android_hardware_HardwareBuffer.h>
#include <android_runtime/android_view_Surface.h>
#include <binder/Parcel.h>
#include <errno.h>
#include <gui/BufferItemConsumer.h>
#include <gui/BufferQueue.h>
#include <gui/IGraphicBufferProducer.h>
#include <gui/Surface.h>
#include <hardware/gralloc.h>
#include <jni.h>
#include <log/log.h>
#include <private/android/AHardwareBufferHelpers.h>
#include <string.h>
#include <system/graphics.h>
#include <system/window.h>
#include <ui/GraphicBuffer.h>

#include <limits>
#include <memory>
#include <mutex>

#include "../graphics/include/andruna/gralloc.h"
#include "andruna_images.h"
#include "andruna_pictures.h"
#include "andruna_view.h"
#include "android_media_Utils.h"
#include "android_os_Parcel.h"

#undef LOG_TAG
#define LOG_TAG "AndrunaView"

using android::BufferItemConsumer;
using android::GraphicBuffer;
using android::sp;
using android::Surface;

namespace {

// Whether a window is a libgui Surface. Others are the compositor's
// (andruna-gles).
bool isSurface(ANativeWindow* w) {
    static const auto dequeue = [] {
        sp<android::IGraphicBufferProducer> producer;
        sp<android::IGraphicBufferConsumer> consumer;
        android::BufferQueue::createBufferQueue(&producer, &consumer);
        return sp<Surface>::make(producer)->ANativeWindow::dequeueBuffer;
    }();
    return w->dequeueBuffer == dequeue;
}

}  // namespace

namespace android {

Parcel* parcelForJavaObject(JNIEnv* env, jobject obj) {
    return andruna_view_parcel(env, obj);
}

sp<Surface> android_view_Surface_getSurface(JNIEnv* env, jobject surface) {
    ANativeWindow* w = andruna_view_surface_window(env, surface);
    if (w == nullptr) return nullptr;
    sp<Surface> r;
    if (isSurface(w)) {
        r = static_cast<Surface*>(w);
    } else {
        ALOGW("a window of the screen has no buffer queue to queue images into");
    }
    w->common.decRef(&w->common);
    return r;
}

jobject android_view_Surface_createFromSurface(JNIEnv* env, const sp<Surface>& surface) {
    return andruna_view_surface_object(env, surface.get());
}

jobject android_view_Surface_createFromIGraphicBufferProducer(
        JNIEnv* env, const sp<IGraphicBufferProducer>& producer) {
    if (producer == nullptr) return nullptr;
    return android_view_Surface_createFromSurface(env, sp<Surface>::make(producer, true));
}

}  // namespace android

extern int register_android_graphics_GraphicBuffer(JNIEnv* env);
extern int register_android_hardware_HardwareBuffer(JNIEnv* env);
extern int register_android_media_ImageReader(JNIEnv* env);
extern int register_android_media_ImageWriter(JNIEnv* env);

void andruna_image_buffers_register(JNIEnv* env) {
    register_android_hardware_HardwareBuffer(env);
    register_android_graphics_GraphicBuffer(env);
    register_android_media_ImageReader(env);
    register_android_media_ImageWriter(env);
}

// ---------------------------------------------------------------------
// libandroid.so's conversions (jni/libandroid_window.cpp)

extern "C" __attribute__((visibility("default"))) AHardwareBuffer* andruna_view_hardware_buffer(
        JNIEnv* env, jobject object) {
    if (object == nullptr) return nullptr;
    return android::android_hardware_HardwareBuffer_getNativeHardwareBuffer(env, object);
}

extern "C" __attribute__((visibility("default"))) jobject andruna_view_hardware_buffer_object(
        JNIEnv* env, AHardwareBuffer* buffer) {
    if (buffer == nullptr) return nullptr;
    return android::android_hardware_HardwareBuffer_createFromAHardwareBuffer(env, buffer);
}

// ---------------------------------------------------------------------
// Pictures from memory (andruna_pictures.h)

struct andruna_pictures {
    sp<Surface> surface;
    int api;
    int32_t format;
};

namespace {

int32_t pictureFormat(ANativeWindow* window) {
    if (window == nullptr || !isSurface(window)) return 0;
    // Asked of the queue: the Surface answers with what its producer set.
    int format = 0;
    if (static_cast<Surface*>(window)->getIGraphicBufferProducer()->query(NATIVE_WINDOW_FORMAT,
                                                                          &format) != 0) {
        return 0;
    }
    return format == HAL_PIXEL_FORMAT_YCbCr_420_888 || format == HAL_PIXEL_FORMAT_BLOB ? format : 0;
}

andruna_pictures* connectPictures(ANativeWindow* window, int32_t api) {
    const int32_t format = pictureFormat(window);
    if (format == 0) return nullptr;
    // A Surface of its own, so that the app's keeps its settings. The app
    // does not control this producer: a picture waits for a free buffer and
    // replaces none the consumer has not taken.
    sp<Surface> s =
            sp<Surface>::make(static_cast<Surface*>(window)->getIGraphicBufferProducer(), false);
    if (native_window_api_connect(s.get(), api) != 0) return nullptr;
    return new andruna_pictures{s, api, format};
}

void disconnectPictures(andruna_pictures* p) {
    if (p == nullptr) return;
    native_window_api_disconnect(p->surface.get(), p->api);
    delete p;
}

// Queues a buffer that `fill` writes: a function of the GraphicBuffer that
// returns a status.
template <typename Fill>
int32_t queuePicture(andruna_pictures* p, int32_t width, int32_t height, int64_t timestampNs,
                     int64_t waitNs, Fill fill) {
    ANativeWindow* w = p->surface.get();
    native_window_set_usage(w, GRALLOC_USAGE_SW_WRITE_OFTEN);
    native_window_set_buffers_format(w, p->format);
    native_window_set_buffers_dimensions(w, width, height);
    native_window_set_buffers_timestamp(w, timestampNs);
    p->surface->setDequeueTimeout(waitNs);
    ANativeWindowBuffer* b = nullptr;
    int fence = -1;
    // No buffer has a fence (ADR 0062).
    if (int r = w->dequeueBuffer(w, &b, &fence); r != 0) {
        const bool none = r == android::TIMED_OUT || r == android::WOULD_BLOCK;
        return none ? -ENOBUFS : r == android::NO_INIT ? -ENODEV : -EIO;
    }
    if (int r = fill(GraphicBuffer::from(b)); r != 0) {
        w->cancelBuffer(w, b, -1);
        ALOGE("a picture of %dx%d was not written: %d", width, height, r);
        return -EIO;
    }
    const int r = w->queueBuffer(w, b, -1);
    return r == 0 ? 0 : r == android::NO_INIT ? -ENODEV : -EIO;
}

int32_t postNv12(andruna_pictures* p, const andruna_nv12_picture* picture, int64_t timestampNs,
                 int64_t waitNs) {
    const int32_t w = picture->width, h = picture->height;
    if (p->format != HAL_PIXEL_FORMAT_YCbCr_420_888 || w <= 0 || h <= 0 || w % 2 != 0 ||
        h % 2 != 0 || picture->stride < w) {
        return -EINVAL;
    }
    return queuePicture(p, w, h, timestampNs, waitNs, [&](const sp<GraphicBuffer>& b) -> int {
        android_ycbcr to{};
        if (int r = b->lockYCbCr(GRALLOC_USAGE_SW_WRITE_OFTEN, &to); r != 0) return r;
        // Andruna's gralloc has this format as NV12 (AndrunaGralloc.cpp).
        const auto copy = [&](void* plane, size_t stride, const uint8_t* from, int32_t rows) {
            auto* row = static_cast<uint8_t*>(plane);
            for (int32_t y = 0; y < rows; y++, row += stride, from += picture->stride) {
                memcpy(row, from, static_cast<size_t>(w));
            }
        };
        copy(to.y, to.ystride, picture->y, h);
        copy(to.cb, to.cstride, picture->cbcr, h / 2);
        return b->unlock();
    });
}

int32_t postBytes(andruna_pictures* p, const uint8_t* bytes, size_t size, int64_t timestampNs,
                  int64_t waitNs) {
    // The size of the picture is at the end of its buffer, which is one row
    // (android_media_Utils.cpp). Rounded up, one buffer serves for many.
    const android::camera3_jpeg_blob_v2 trailer = {android::CAMERA3_JPEG_BLOB_ID,
                                                   static_cast<uint32_t>(size)};
    constexpr size_t kStep = 1 << 16;
    if (p->format != HAL_PIXEL_FORMAT_BLOB || size == 0 ||
        size > static_cast<size_t>(std::numeric_limits<int32_t>::max()) - 2 * kStep) {
        return -EINVAL;
    }
    const size_t row = (size + sizeof(trailer) + kStep - 1) & ~(kStep - 1);
    return queuePicture(p, static_cast<int32_t>(row), 1, timestampNs, waitNs,
                        [&](const sp<GraphicBuffer>& b) -> int {
                            void* to = nullptr;
                            if (int r = b->lock(GRALLOC_USAGE_SW_WRITE_OFTEN, &to); r != 0) return r;
                            auto* d = static_cast<uint8_t*>(to);
                            memcpy(d, bytes, size);
                            memcpy(d + row - sizeof(trailer), &trailer, sizeof(trailer));
                            return b->unlock();
                        });
}

void drawingTime(ANativeWindow* window, int64_t timestampNs) {
    native_window_set_buffers_timestamp(window, timestampNs);
}

void drawingDone(ANativeWindow* window) {
    native_window_set_buffers_timestamp(window, NATIVE_WINDOW_TIMESTAMP_AUTO);
    // A window of the screen has no queue that another producer waits for.
    if (isSurface(window)) native_window_api_disconnect(window, NATIVE_WINDOW_API_CPU);
}

}  // namespace

const andruna_picture_functions* andruna_view_pictures() {
    static constexpr andruna_picture_functions functions = {
            .format = pictureFormat,
            .connect = connectPictures,
            .disconnect = disconnectPictures,
            .post_nv12 = postNv12,
            .post_bytes = postBytes,
            .drawing_time = drawingTime,
            .drawing_done = drawingDone,
    };
    return &functions;
}

// ---------------------------------------------------------------------
// The consumer of the NDK's AImageReader (andruna_images.h)

namespace {

// Passes the queue's events on. The consumer has only a weak reference.
struct Events : public android::ConsumerBase::FrameAvailableListener,
                public BufferItemConsumer::BufferFreedListener {
    std::mutex mu;  // held while an event is passed on
    andruna_image_events events{};
    void* context = nullptr;

    void onFrameAvailable(const android::BufferItem&) override {
        std::lock_guard<std::mutex> g(mu);
        if (events.frame != nullptr) events.frame(context);
    }
    void onBufferFreed(const sp<GraphicBuffer>& b) override {
        std::lock_guard<std::mutex> g(mu);
        if (events.removed == nullptr) return;
        AHardwareBuffer* h = android::AHardwareBuffer_from_GraphicBuffer(b.get());
        AHardwareBuffer_acquire(h);
        events.removed(context, h);
    }
};

// Images of a reader have their first row on top, as ImageReader's
// (patches/frameworks/base/0016).
uint64_t consumerUsage(uint64_t usage) {
    return android::AHardwareBuffer_convertToGrallocUsageBits(usage) |
            ANDRUNA_GRALLOC_USAGE_TOP_DOWN;
}

}  // namespace

// Its images keep it alive.
struct andruna_image_queue {
    sp<BufferItemConsumer> consumer;
    sp<Surface> surface;
    sp<Events> events = sp<Events>::make();
    std::mutex mu;
    std::shared_ptr<andruna_image_queue> self;  // until it is closed
    int32_t format = 0;
    uint64_t usage = 0;
    int32_t maxImages = 0;
    int32_t acquired = 0;
};

struct andruna_image {
    std::shared_ptr<andruna_image_queue> queue;
    android::BufferItem item;
    int32_t format;  // the queue's when the image was acquired
    uint64_t usage;
    std::mutex mu;
    bool locked = false;
    android::LockedImage planes;
};

namespace {

andruna_image_queue* createImages(int32_t width, int32_t height, int32_t halFormat,
                                  int32_t dataspace, uint64_t usage, int32_t maxImages) {
    auto q = std::make_shared<andruna_image_queue>();
    std::tie(q->consumer, q->surface) =
            BufferItemConsumer::create(consumerUsage(usage), maxImages, /*controlledByApp=*/true);
    if (q->consumer == nullptr || q->surface == nullptr) return nullptr;
    q->consumer->setName(android::String8("AImageReader"));
    q->consumer->setFrameAvailableListener(q->events);
    q->consumer->setBufferFreedListener(q->events);
    q->format = halFormat;
    q->usage = usage;
    q->maxImages = maxImages;
    if (q->consumer->setDefaultBufferSize(static_cast<uint32_t>(width),
                                          static_cast<uint32_t>(height)) != 0 ||
        q->consumer->setDefaultBufferFormat(halFormat) != 0 ||
        q->consumer->setDefaultBufferDataSpace(static_cast<android_dataspace>(dataspace)) != 0) {
        return nullptr;
    }
    q->self = q;
    return q.get();
}

void listenImages(andruna_image_queue* q, const andruna_image_events* events, void* context) {
    std::lock_guard<std::mutex> g(q->events->mu);
    q->events->events = events != nullptr ? *events : andruna_image_events{};
    q->events->context = context;
}

void closeImages(andruna_image_queue* q) {
    listenImages(q, nullptr, nullptr);
    q->consumer->abandon();
    std::shared_ptr<andruna_image_queue> self;
    std::lock_guard<std::mutex> g(q->mu);
    self.swap(q->self);
    // `g` unlocks before `self`, declared first, drops the queue.
}

ANativeWindow* imagesWindow(andruna_image_queue* q) {
    return q->surface.get();
}

bool setImageSize(andruna_image_queue* q, int32_t width, int32_t height) {
    return q->consumer->setDefaultBufferSize(static_cast<uint32_t>(width),
                                             static_cast<uint32_t>(height)) == 0;
}

bool setImageFormat(andruna_image_queue* q, int32_t halFormat) {
    std::lock_guard<std::mutex> g(q->mu);
    if (q->consumer->setDefaultBufferFormat(halFormat) != 0) return false;
    q->format = halFormat;
    return true;
}

bool setImageDataspace(andruna_image_queue* q, int32_t dataspace) {
    return q->consumer->setDefaultBufferDataSpace(static_cast<android_dataspace>(dataspace)) == 0;
}

bool setImageUsage(andruna_image_queue* q, uint64_t usage) {
    std::lock_guard<std::mutex> g(q->mu);
    if (q->consumer->setConsumerUsageBits(consumerUsage(usage)) != 0) return false;
    q->usage = usage;
    return true;
}

bool setMaxImages(andruna_image_queue* q, int32_t maxImages) {
    std::lock_guard<std::mutex> g(q->mu);
    if (maxImages < q->acquired || q->consumer->setMaxAcquiredBufferCount(maxImages) != 0) {
        return false;
    }
    q->maxImages = maxImages;
    return true;
}

int32_t acquireImage(andruna_image_queue* q, andruna_image** image, andruna_image_info* info) {
    std::lock_guard<std::mutex> g(q->mu);
    if (q->acquired >= q->maxImages) return 2;
    auto i = std::make_unique<andruna_image>();
    if (int r = q->consumer->acquireBuffer(&i->item, 0); r != 0) {
        if (r == android::BufferQueue::NO_BUFFER_AVAILABLE) return 1;
        return r == android::INVALID_OPERATION ? 2 : -EIO;
    }
    q->acquired++;
    i->queue = q->self;
    i->format = q->format;
    i->usage = q->usage;
    const android::BufferItem& item = i->item;
    // An encoded picture is one row of bytes; its size is the reader's.
    const bool encoded = q->format == HAL_PIXEL_FORMAT_BLOB;
    info->width = encoded ? 0 : android::getBufferWidth(&i->item);
    info->height = encoded ? 0 : android::getBufferHeight(&i->item);
    const bool cropped = !item.mCrop.isEmpty();
    info->crop_left = cropped ? item.mCrop.left : 0;
    info->crop_top = cropped ? item.mCrop.top : 0;
    info->crop_right = cropped ? item.mCrop.right : info->width;
    info->crop_bottom = cropped ? item.mCrop.bottom : info->height;
    info->transform = static_cast<int32_t>(item.mTransform);
    info->dataspace = static_cast<int32_t>(item.mDataSpace);
    info->timestamp = item.mTimestamp;
    *image = i.release();
    return 0;
}

void releaseImage(andruna_image* i) {
    andruna_image_queue* q = i->queue.get();
    if (i->locked) i->item.mGraphicBuffer->unlock();
    q->consumer->releaseBuffer(i->item);
    {
        std::lock_guard<std::mutex> g(q->mu);
        q->acquired--;
    }
    delete i;
}

bool imagePlane(andruna_image* i, int32_t index, andruna_image_plane* plane) {
    std::lock_guard<std::mutex> g(i->mu);
    if (!i->locked) {
        const auto usage = static_cast<uint32_t>(
                android::AHardwareBuffer_convertToGrallocUsageBits(i->usage) &
                (GRALLOC_USAGE_SW_READ_MASK | GRALLOC_USAGE_SW_WRITE_MASK));
        if (android::lockImageFromBuffer(&i->item, usage, -1, &i->planes) != 0) return false;
        i->locked = true;
    }
    int pixelStride = 0, rowStride = 0;
    if (android::getLockedImageInfo(&i->planes, index, i->format, &plane->data, &plane->bytes,
                                    &pixelStride, &rowStride) != 0) {
        return false;
    }
    plane->pixel_stride = pixelStride;
    plane->row_stride = rowStride;
    return true;
}

AHardwareBuffer* imageHardwareBuffer(andruna_image* i) {
    return android::AHardwareBuffer_from_GraphicBuffer(i->item.mGraphicBuffer.get());
}

}  // namespace

const andruna_image_functions* andruna_view_images() {
    static constexpr andruna_image_functions functions = {
            .create = createImages,
            .close = closeImages,
            .window = imagesWindow,
            .listen = listenImages,
            .set_size = setImageSize,
            .set_format = setImageFormat,
            .set_dataspace = setImageDataspace,
            .set_usage = setImageUsage,
            .set_max_images = setMaxImages,
            .acquire = acquireImage,
            .release = releaseImage,
            .plane = imagePlane,
            .hardware_buffer = imageHardwareBuffer,
            .release_hardware_buffer = AHardwareBuffer_release,
    };
    return &functions;
}
