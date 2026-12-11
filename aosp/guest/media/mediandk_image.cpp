// Andruna: the NDK's AImageReader and AImage (ADR 0198) on the image queues
// android.media.ImageReader has (jni/image_queue.h, ADR 0156), so that the
// camera, CPU drawing and video decoders fill both alike.
//
// Images are CPU memory: AImage_getHardwareBuffer is
// AMEDIA_ERROR_UNSUPPORTED, and producers that need graphic buffers (EGL)
// cannot queue (docs/plan/quality-debt.md).

#include <errno.h>
#include <string.h>
#include <unistd.h>

#include <android/hardware_buffer.h>
#include <android/native_window.h>
#include <cutils/native_handle.h>
#include <media/NdkImageReader.h>
#include <system/graphics.h>

#include <condition_variable>
#include <memory>
#include <mutex>
#include <thread>

#include "../jni/image_queue.h"

namespace {

constexpr int32_t kMaxSlots = 64;  // BufferQueueDefs::NUM_BUFFER_SLOTS
constexpr int32_t kYcbcrP010 = 0x36;

// Planes of a public format, or -1 for a format AImageReader does not take.
int32_t planesOf(int32_t format) {
    switch (format) {
        case AIMAGE_FORMAT_YUV_420_888:
        case kYcbcrP010:
            return 3;
        case AIMAGE_FORMAT_PRIVATE:
            return 0;
        case AIMAGE_FORMAT_RGBA_8888:
        case AIMAGE_FORMAT_RGBX_8888:
        case AIMAGE_FORMAT_RGB_888:
        case AIMAGE_FORMAT_RGB_565:
        case AIMAGE_FORMAT_RGBA_FP16:
        case AIMAGE_FORMAT_JPEG:
        case AIMAGE_FORMAT_RAW16:
        case AIMAGE_FORMAT_RAW_PRIVATE:
        case AIMAGE_FORMAT_RAW10:
        case AIMAGE_FORMAT_RAW12:
        case AIMAGE_FORMAT_RAW14:
        case AIMAGE_FORMAT_DEPTH16:
        case AIMAGE_FORMAT_DEPTH_POINT_CLOUD:
        case AIMAGE_FORMAT_Y8:
        case AIMAGE_FORMAT_HEIC:
        case AIMAGE_FORMAT_DEPTH_JPEG:
            return 1;
        default:
            return -1;
    }
}

// libui's mapPublicFormatToHalFormat and -Dataspace, for the formats above.
int32_t halFormatOf(int32_t format) {
    switch (format) {
        case AIMAGE_FORMAT_JPEG:
        case AIMAGE_FORMAT_HEIC:
        case AIMAGE_FORMAT_DEPTH_JPEG:
        case AIMAGE_FORMAT_DEPTH_POINT_CLOUD:
            return HAL_PIXEL_FORMAT_BLOB;
        case AIMAGE_FORMAT_DEPTH16:
            return HAL_PIXEL_FORMAT_Y16;
        default:
            return format;
    }
}

int32_t dataspaceOf(int32_t format) {
    switch (format) {
        case AIMAGE_FORMAT_JPEG:
            return HAL_DATASPACE_V0_JFIF;
        case AIMAGE_FORMAT_HEIC:
            return HAL_DATASPACE_HEIF;
        case AIMAGE_FORMAT_DEPTH_JPEG:
            return HAL_DATASPACE_DYNAMIC_DEPTH;
        case AIMAGE_FORMAT_DEPTH_POINT_CLOUD:
        case AIMAGE_FORMAT_DEPTH16:
            return HAL_DATASPACE_DEPTH;
        case AIMAGE_FORMAT_YUV_420_888:
            return HAL_DATASPACE_V0_JFIF;
        default:
            return HAL_DATASPACE_UNKNOWN;
    }
}

// libui's mapHalFormatDataspaceToPublicFormat, for the formats above.
int32_t publicFormatOf(int32_t halFormat, int32_t dataspace) {
    if (halFormat == HAL_PIXEL_FORMAT_BLOB) {
        switch (dataspace) {
            case HAL_DATASPACE_HEIF: return AIMAGE_FORMAT_HEIC;
            case HAL_DATASPACE_DYNAMIC_DEPTH: return AIMAGE_FORMAT_DEPTH_JPEG;
            case HAL_DATASPACE_DEPTH: return AIMAGE_FORMAT_DEPTH_POINT_CLOUD;
            default: return AIMAGE_FORMAT_JPEG;
        }
    }
    if (halFormat == HAL_PIXEL_FORMAT_Y16 && dataspace == HAL_DATASPACE_DEPTH) {
        return AIMAGE_FORMAT_DEPTH16;
    }
    return halFormat;
}

// Calls the app's listener on a thread of the reader, once for each frame,
// as AOSP does on the reader's looper. Shared with the thread, so that a
// reader deleted from its own callback ends cleanly.
struct Listener {
    std::mutex mu;
    std::condition_variable cv;
    AImageReader* reader = nullptr;
    AImageReader_ImageListener listener{};
    int frames = 0;
    bool quit = false;

    static void frame(void* context) {
        auto* l = static_cast<Listener*>(context);
        std::lock_guard<std::mutex> g(l->mu);
        // Frames without a listener are not announced later.
        if (l->listener.onImageAvailable == nullptr) return;
        l->frames++;
        l->cv.notify_one();
    }

    static void run(std::shared_ptr<Listener> l) {
        std::unique_lock<std::mutex> g(l->mu);
        while (true) {
            l->cv.wait(g, [&] { return l->quit || l->frames > 0; });
            if (l->quit) return;
            l->frames--;
            const AImageReader_ImageListener cb = l->listener;
            AImageReader* reader = l->reader;
            if (cb.onImageAvailable == nullptr) continue;
            g.unlock();
            cb.onImageAvailable(cb.context, reader);
            g.lock();
        }
    }
};

int bytesPerPixel(int32_t halFormat) {
    switch (halFormat) {
        case HAL_PIXEL_FORMAT_RGBA_8888:
        case HAL_PIXEL_FORMAT_RGBX_8888:
            return 4;
        case HAL_PIXEL_FORMAT_RGB_888:
            return 3;
        case HAL_PIXEL_FORMAT_RGB_565:
            return 2;
        default:
            return 0;
    }
}

}  // namespace

struct AImageReader {
    ANativeWindow* queue = nullptr;
    mutable std::mutex mu;
    int32_t width, height, format, maxImages;
    int32_t dataspace;
    uint64_t usage;
    std::shared_ptr<Listener> listener = std::make_shared<Listener>();
    std::thread thread;
};

struct AImage {
    void* image;
    andruna_image_info info;
    int32_t format;
    int32_t planes;
    uint64_t usage;
};

namespace {

media_status_t acquire(AImageReader* r, AImage** out) {
    void* image = nullptr;
    andruna_image_info info{};
    info.size = sizeof(info);
    switch (andruna_image_queue_acquire(r->queue, &image, &info)) {
        case 0: break;
        case 1: return AMEDIA_IMGREADER_NO_BUFFER_AVAILABLE;
        default: return AMEDIA_IMGREADER_MAX_IMAGES_ACQUIRED;
    }
    std::lock_guard<std::mutex> g(r->mu);
    info.dataspace = r->dataspace;
    *out = new AImage{image, info, r->format, planesOf(r->format), r->usage};
    return AMEDIA_OK;
}

// The checks AOSP makes before it reads an image's planes.
media_status_t readable(const AImage* image, int plane) {
    if ((image->usage & AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN) == 0) {
        return AMEDIA_IMGREADER_CANNOT_LOCK_IMAGE;
    }
    if (plane < 0 || plane >= image->planes) return AMEDIA_ERROR_INVALID_PARAMETER;
    return AMEDIA_OK;
}

}  // namespace

extern "C" {

media_status_t AImageReader_newWithUsage(int32_t width, int32_t height, int32_t format,
                                         uint64_t usage, int32_t maxImages, AImageReader** reader) {
    if (reader == nullptr || width < 1 || height < 1 || maxImages < 1 || maxImages > kMaxSlots) {
        return AMEDIA_ERROR_INVALID_PARAMETER;
    }
    *reader = nullptr;
    if (planesOf(format) < 0 ||
        (format == AIMAGE_FORMAT_PRIVATE && (usage & AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN))) {
        return AMEDIA_ERROR_INVALID_PARAMETER;
    }
    auto* r = new AImageReader();
    r->width = width;
    r->height = height;
    r->format = format;
    r->maxImages = maxImages;
    r->usage = usage;
    r->dataspace = dataspaceOf(format);
    r->queue = andruna_image_queue_create(width, height, halFormatOf(format), r->dataspace, usage,
                                          maxImages);
    r->listener->reader = r;
    andruna_image_queue_listen(r->queue, Listener::frame, r->listener.get());
    *reader = r;
    return AMEDIA_OK;
}

media_status_t AImageReader_new(int32_t width, int32_t height, int32_t format, int32_t maxImages,
                                AImageReader** reader) {
    return AImageReader_newWithUsage(width, height, format, AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN,
                                     maxImages, reader);
}

media_status_t AImageReader_newWithDataSpace(int32_t width, int32_t height, uint64_t usage,
                                             int32_t maxImages, uint32_t hardwareBufferFormat,
                                             int32_t dataSpace, AImageReader** reader) {
    return AImageReader_newWithUsage(width, height,
                                     publicFormatOf(int32_t(hardwareBufferFormat), dataSpace), usage,
                                     maxImages, reader);
}

void AImageReader_delete(AImageReader* r) {
    if (r == nullptr) return;
    andruna_image_queue_listen(r->queue, nullptr, nullptr);
    {
        std::lock_guard<std::mutex> g(r->listener->mu);
        r->listener->quit = true;
        r->listener->cv.notify_one();
    }
    if (r->thread.joinable()) {
        if (r->thread.get_id() == std::this_thread::get_id()) {
            r->thread.detach();  // deleted from its callback
        } else {
            r->thread.join();
        }
    }
    andruna_image_queue_close(r->queue);
    delete r;
}

media_status_t AImageReader_getWindow(AImageReader* r, ANativeWindow** window) {
    if (r == nullptr || window == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    *window = r->queue;
    return AMEDIA_OK;
}

// A hwbinder token of the window, for vendor processes (LL-NDK).
__attribute__((visibility("default"))) media_status_t AImageReader_getWindowNativeHandle(
        AImageReader* r, native_handle_t** handle) {
    if (r == nullptr || handle == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    *handle = nullptr;
    return AMEDIA_ERROR_UNSUPPORTED;
}

#define GETTER(fn, field)                                                                   \
    media_status_t fn(const AImageReader* r, int32_t* out) {                                \
        if (r == nullptr || out == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;          \
        std::lock_guard<std::mutex> g(r->mu);                                               \
        *out = r->field;                                                                    \
        return AMEDIA_OK;                                                                   \
    }
GETTER(AImageReader_getWidth, width)
GETTER(AImageReader_getHeight, height)
GETTER(AImageReader_getFormat, format)
GETTER(AImageReader_getMaxImages, maxImages)
#undef GETTER

media_status_t AImageReader_acquireNextImageAsync(AImageReader* r, AImage** image, int* fence) {
    if (r == nullptr || image == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    *image = nullptr;
    if (fence != nullptr) *fence = -1;  // the producer is done with a queued image
    return acquire(r, image);
}

media_status_t AImageReader_acquireLatestImageAsync(AImageReader* r, AImage** image, int* fence) {
    if (r == nullptr || image == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    *image = nullptr;
    if (fence != nullptr) *fence = -1;
    const media_status_t first = acquire(r, image);
    if (first != AMEDIA_OK) return first;
    AImage* next = nullptr;
    while (acquire(r, &next) == AMEDIA_OK) {
        AImage_delete(*image);
        *image = next;
    }
    return AMEDIA_OK;
}

media_status_t AImageReader_acquireNextImage(AImageReader* r, AImage** image) {
    return AImageReader_acquireNextImageAsync(r, image, nullptr);
}

media_status_t AImageReader_acquireLatestImage(AImageReader* r, AImage** image) {
    return AImageReader_acquireLatestImageAsync(r, image, nullptr);
}

media_status_t AImageReader_setImageListener(AImageReader* r, AImageReader_ImageListener* listener) {
    if (r == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    std::lock_guard<std::mutex> g(r->listener->mu);
    r->listener->listener = listener != nullptr ? *listener : AImageReader_ImageListener{};
    if (listener == nullptr) r->listener->frames = 0;
    if (listener != nullptr && !r->thread.joinable()) {
        r->thread = std::thread(Listener::run, r->listener);
    }
    return AMEDIA_OK;
}

// Buffers are the reader's own memory and never graphic buffers, so none
// is ever removed.
media_status_t AImageReader_setBufferRemovedListener(AImageReader* r,
                                                     AImageReader_BufferRemovedListener*) {
    return r == nullptr ? AMEDIA_ERROR_INVALID_PARAMETER : AMEDIA_OK;
}

__attribute__((visibility("default"))) media_status_t AImageReader_setUsage(AImageReader* r,
                                                                           uint64_t usage) {
    if (r == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    std::lock_guard<std::mutex> g(r->mu);
    r->usage = usage;
    return AMEDIA_OK;
}

__attribute__((visibility("default"))) media_status_t AImageReader_setMaxImages(AImageReader* r,
                                                                               int32_t maxImages) {
    if (r == nullptr || maxImages < 1 || maxImages > kMaxSlots) return AMEDIA_ERROR_INVALID_PARAMETER;
    std::lock_guard<std::mutex> g(r->mu);
    r->maxImages = maxImages;
    andruna_image_queue_set(r->queue, 0, 0, 0, maxImages);
    return AMEDIA_OK;
}

media_status_t AImageReader_setDefaultBufferSize(AImageReader* r, int32_t width, int32_t height) {
    if (r == nullptr || width < 1 || height < 1) return AMEDIA_ERROR_INVALID_PARAMETER;
    std::lock_guard<std::mutex> g(r->mu);
    r->width = width;
    r->height = height;
    andruna_image_queue_set(r->queue, width, height, 0, 0);
    return AMEDIA_OK;
}

media_status_t AImageReader_setDefaultBufferDataSpace(AImageReader* r, int32_t dataSpace) {
    if (r == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    std::lock_guard<std::mutex> g(r->mu);
    r->dataspace = dataSpace;
    return AMEDIA_OK;
}

media_status_t AImageReader_setDefaultAHardwareBufferFormat(AImageReader* r, int32_t format) {
    if (r == nullptr || format < 1) return AMEDIA_ERROR_INVALID_PARAMETER;
    std::lock_guard<std::mutex> g(r->mu);
    r->format = format;
    andruna_image_queue_set(r->queue, 0, 0, format, 0);
    return AMEDIA_OK;
}

// ---------------------------------------------------------------------
// AImage

void AImage_deleteAsync(AImage* image, int releaseFenceFd) {
    if (releaseFenceFd >= 0) close(releaseFenceFd);
    if (image == nullptr) return;
    andruna_image_queue_release(image->image);
    delete image;
}

void AImage_delete(AImage* image) { AImage_deleteAsync(image, -1); }

#define GETTER(fn, type, value)                                                             \
    media_status_t fn(const AImage* image, type* out) {                                     \
        if (image == nullptr || out == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;      \
        *out = value;                                                                       \
        return AMEDIA_OK;                                                                   \
    }
GETTER(AImage_getWidth, int32_t, image->info.width)
GETTER(AImage_getHeight, int32_t, image->info.height)
GETTER(AImage_getFormat, int32_t, image->format)
GETTER(AImage_getTimestamp, int64_t, image->info.timestamp)
GETTER(AImage_getNumberOfPlanes, int32_t, image->planes)
GETTER(AImage_getDataSpace, int32_t, image->info.dataspace)
GETTER(AImage_getCropRect, AImageCropRect,
       (AImageCropRect{0, 0, image->info.width, image->info.height}))
#undef GETTER

media_status_t AImage_getTransform(AImage* image, int32_t* transform) {
    if (image == nullptr || transform == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    *transform = 0;
    return AMEDIA_OK;
}

media_status_t AImage_getPlanePixelStride(const AImage* image, int plane, int32_t* pixelStride) {
    if (image == nullptr || pixelStride == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    const media_status_t s = readable(image, plane);
    if (s != AMEDIA_OK) return s;
    if (image->info.format == HAL_PIXEL_FORMAT_YCBCR_420_888) {
        *pixelStride = plane == 0 ? 1 : 2;
        return AMEDIA_OK;
    }
    const int bpp = bytesPerPixel(image->info.format);
    if (bpp == 0) return AMEDIA_ERROR_UNSUPPORTED;  // encoded: no strides, as on Android
    *pixelStride = bpp;
    return AMEDIA_OK;
}

media_status_t AImage_getPlaneRowStride(const AImage* image, int plane, int32_t* rowStride) {
    if (image == nullptr || rowStride == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    const media_status_t s = readable(image, plane);
    if (s != AMEDIA_OK) return s;
    if (image->info.format == HAL_PIXEL_FORMAT_YCBCR_420_888) {
        *rowStride = image->info.stride;
        return AMEDIA_OK;
    }
    const int bpp = bytesPerPixel(image->info.format);
    if (bpp == 0) return AMEDIA_ERROR_UNSUPPORTED;
    *rowStride = image->info.stride * bpp;
    return AMEDIA_OK;
}

media_status_t AImage_getPlaneData(const AImage* image, int plane, uint8_t** data, int* length) {
    if (image == nullptr || data == nullptr || length == nullptr) {
        return AMEDIA_ERROR_INVALID_PARAMETER;
    }
    const media_status_t s = readable(image, plane);
    if (s != AMEDIA_OK) return s;
    uint8_t* d = image->info.data;
    if (image->info.format == HAL_PIXEL_FORMAT_YCBCR_420_888) {
        const size_t y = size_t(image->info.stride) * size_t(image->info.height);
        const size_t c = size_t(image->info.stride) * size_t(image->info.height / 2);
        *data = plane == 0 ? d : d + y + (plane - 1);
        *length = int(plane == 0 ? y : c - 1);
        return AMEDIA_OK;
    }
    *data = d;
    *length = int(image->info.bytes);
    return AMEDIA_OK;
}

media_status_t AImage_getHardwareBuffer(const AImage* image, AHardwareBuffer** buffer) {
    if (image == nullptr || buffer == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    *buffer = nullptr;
    return AMEDIA_ERROR_UNSUPPORTED;
}

}  // extern "C"
