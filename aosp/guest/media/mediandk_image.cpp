// Andruna: the NDK's AImageReader and AImage (ADR 0198) on a buffer queue of
// libandruna_view.so (view/andruna_images.h, ADR 0278), as
// android.media.ImageReader's, so that the camera, video decoders, EGL and
// CPU drawing fill both alike.

#include <dlfcn.h>
#include <string.h>
#include <unistd.h>

#include <android/hardware_buffer.h>
#include <android/native_window.h>
#include <cutils/native_handle.h>
#include <media/NdkImageReader.h>
#include <system/graphics.h>

#include <condition_variable>
#include <deque>
#include <memory>
#include <mutex>
#include <thread>

#include "../view/andruna_images.h"

namespace {

// The functions of libandruna_view.so, which libandroid_runtime opens at
// start; null in a process without it.
const andruna_image_functions* images() {
    static const andruna_image_functions* functions = [] {
        void* view = dlopen("libandruna_view.so", RTLD_NOW | RTLD_NOLOAD);
        auto get = view != nullptr ? reinterpret_cast<decltype(&andruna_view_images)>(
                                             dlsym(view, "andruna_view_images"))
                                   : nullptr;
        return get != nullptr ? get() : nullptr;
    }();
    return functions;
}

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

// Calls the app's listeners on a thread of the reader, as AOSP does on the
// reader's looper: once for each frame, and for each buffer the queue no
// longer uses. Shared with the thread, so that a reader deleted from its
// own callback ends cleanly.
struct Listener {
    std::mutex mu;
    std::condition_variable cv;
    AImageReader* reader = nullptr;
    AImageReader_ImageListener image{};
    AImageReader_BufferRemovedListener removed{};
    std::deque<AHardwareBuffer*> events;  // null: a frame
    bool quit = false;

    ~Listener() { drop(); }

    void drop() {
        for (AHardwareBuffer* b : events) {
            if (b != nullptr) images()->release_hardware_buffer(b);
        }
        events.clear();
    }

    void add(AHardwareBuffer* event) {
        events.push_back(event);
        cv.notify_one();
    }

    // Events without a listener are not announced later.
    static void onFrame(void* context) {
        auto* l = static_cast<Listener*>(context);
        std::lock_guard<std::mutex> g(l->mu);
        if (l->image.onImageAvailable != nullptr) l->add(nullptr);
    }
    static void onRemoved(void* context, AHardwareBuffer* buffer) {
        auto* l = static_cast<Listener*>(context);
        std::lock_guard<std::mutex> g(l->mu);
        if (l->removed.onBufferRemoved != nullptr) {
            l->add(buffer);
        } else {
            images()->release_hardware_buffer(buffer);
        }
    }

    static void run(std::shared_ptr<Listener> l) {
        std::unique_lock<std::mutex> g(l->mu);
        while (true) {
            l->cv.wait(g, [&] { return l->quit || !l->events.empty(); });
            if (l->quit) return;
            AHardwareBuffer* const buffer = l->events.front();
            l->events.pop_front();
            const AImageReader_ImageListener image = l->image;
            const AImageReader_BufferRemovedListener removed = l->removed;
            AImageReader* reader = l->reader;
            g.unlock();
            if (buffer == nullptr) {
                if (image.onImageAvailable != nullptr) image.onImageAvailable(image.context, reader);
            } else {
                if (removed.onBufferRemoved != nullptr) {
                    removed.onBufferRemoved(removed.context, reader, buffer);
                }
                images()->release_hardware_buffer(buffer);
            }
            g.lock();
        }
    }
};

}  // namespace

struct AImageReader {
    andruna_image_queue* queue = nullptr;
    mutable std::mutex mu;
    int32_t width, height, format, maxImages;
    int32_t dataspace;
    uint64_t usage;
    std::shared_ptr<Listener> listener = std::make_shared<Listener>();
    std::thread thread;
};

struct AImage {
    andruna_image* image;
    andruna_image_info info;
    int32_t format;
    int32_t planes;
    uint64_t usage;
};

namespace {

media_status_t acquire(AImageReader* r, AImage** out) {
    andruna_image* image = nullptr;
    andruna_image_info info{};
    switch (images()->acquire(r->queue, &image, &info)) {
        case 0: break;
        case 1: return AMEDIA_IMGREADER_NO_BUFFER_AVAILABLE;
        case 2: return AMEDIA_IMGREADER_MAX_IMAGES_ACQUIRED;
        default: return AMEDIA_ERROR_UNKNOWN;
    }
    std::lock_guard<std::mutex> g(r->mu);
    if (info.width == 0) {  // an encoded picture
        info.crop_right = info.width = r->width;
        info.crop_bottom = info.height = r->height;
    }
    *out = new AImage{image, info, r->format, planesOf(r->format), r->usage};
    return AMEDIA_OK;
}

// The plane of an image, after the checks AOSP makes.
media_status_t readPlane(const AImage* image, int plane, andruna_image_plane* out) {
    if ((image->usage & AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN) == 0) {
        return AMEDIA_IMGREADER_CANNOT_LOCK_IMAGE;
    }
    if (plane < 0 || plane >= image->planes) return AMEDIA_ERROR_INVALID_PARAMETER;
    return images()->plane(image->image, plane, out) ? AMEDIA_OK
                                                     : AMEDIA_IMGREADER_CANNOT_LOCK_IMAGE;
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
    if (images() == nullptr) return AMEDIA_ERROR_UNSUPPORTED;
    const int32_t dataspace = dataspaceOf(format);
    andruna_image_queue* queue = images()->create(width, height, halFormatOf(format), dataspace,
                                                  usage, maxImages);
    if (queue == nullptr) return AMEDIA_ERROR_UNKNOWN;
    auto* r = new AImageReader();
    r->width = width;
    r->height = height;
    r->format = format;
    r->maxImages = maxImages;
    r->usage = usage;
    r->dataspace = dataspace;
    r->queue = queue;
    r->listener->reader = r;
    const andruna_image_events events = {Listener::onFrame, Listener::onRemoved};
    images()->listen(queue, &events, r->listener.get());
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
    images()->listen(r->queue, nullptr, nullptr);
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
    images()->close(r->queue);
    delete r;
}

media_status_t AImageReader_getWindow(AImageReader* r, ANativeWindow** window) {
    if (r == nullptr || window == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    *window = images()->window(r->queue);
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
    r->listener->image = listener != nullptr ? *listener : AImageReader_ImageListener{};
    if (listener != nullptr && !r->thread.joinable()) {
        r->thread = std::thread(Listener::run, r->listener);
    }
    return AMEDIA_OK;
}

media_status_t AImageReader_setBufferRemovedListener(AImageReader* r,
                                                     AImageReader_BufferRemovedListener* listener) {
    if (r == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    std::lock_guard<std::mutex> g(r->listener->mu);
    r->listener->removed = listener != nullptr ? *listener : AImageReader_BufferRemovedListener{};
    if (listener != nullptr && !r->thread.joinable()) {
        r->thread = std::thread(Listener::run, r->listener);
    }
    return AMEDIA_OK;
}

__attribute__((visibility("default"))) media_status_t AImageReader_setUsage(AImageReader* r,
                                                                           uint64_t usage) {
    if (r == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    std::lock_guard<std::mutex> g(r->mu);
    if (!images()->set_usage(r->queue, usage)) return AMEDIA_ERROR_UNKNOWN;
    r->usage = usage;
    return AMEDIA_OK;
}

__attribute__((visibility("default"))) media_status_t AImageReader_setMaxImages(AImageReader* r,
                                                                               int32_t maxImages) {
    if (r == nullptr || maxImages < 1 || maxImages > kMaxSlots) return AMEDIA_ERROR_INVALID_PARAMETER;
    std::lock_guard<std::mutex> g(r->mu);
    if (!images()->set_max_images(r->queue, maxImages)) return AMEDIA_ERROR_INVALID_PARAMETER;
    r->maxImages = maxImages;
    return AMEDIA_OK;
}

media_status_t AImageReader_setDefaultBufferSize(AImageReader* r, int32_t width, int32_t height) {
    if (r == nullptr || width < 1 || height < 1) return AMEDIA_ERROR_INVALID_PARAMETER;
    std::lock_guard<std::mutex> g(r->mu);
    if (!images()->set_size(r->queue, width, height)) return AMEDIA_ERROR_UNKNOWN;
    r->width = width;
    r->height = height;
    return AMEDIA_OK;
}

media_status_t AImageReader_setDefaultBufferDataSpace(AImageReader* r, int32_t dataSpace) {
    if (r == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    std::lock_guard<std::mutex> g(r->mu);
    if (!images()->set_dataspace(r->queue, dataSpace)) return AMEDIA_ERROR_UNKNOWN;
    r->dataspace = dataSpace;
    return AMEDIA_OK;
}

media_status_t AImageReader_setDefaultAHardwareBufferFormat(AImageReader* r, int32_t format) {
    if (r == nullptr || format < 1) return AMEDIA_ERROR_INVALID_PARAMETER;
    std::lock_guard<std::mutex> g(r->mu);
    if (!images()->set_format(r->queue, format)) return AMEDIA_ERROR_UNKNOWN;
    r->format = format;
    return AMEDIA_OK;
}

// ---------------------------------------------------------------------
// AImage

void AImage_deleteAsync(AImage* image, int releaseFenceFd) {
    if (releaseFenceFd >= 0) close(releaseFenceFd);
    if (image == nullptr) return;
    images()->release(image->image);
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
       (AImageCropRect{image->info.crop_left, image->info.crop_top, image->info.crop_right,
                       image->info.crop_bottom}))
#undef GETTER

media_status_t AImage_getTransform(AImage* image, int32_t* transform) {
    if (image == nullptr || transform == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    *transform = image->info.transform;
    return AMEDIA_OK;
}

media_status_t AImage_getPlanePixelStride(const AImage* image, int plane, int32_t* pixelStride) {
    if (image == nullptr || pixelStride == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    andruna_image_plane p{};
    const media_status_t s = readPlane(image, plane, &p);
    if (s != AMEDIA_OK) return s;
    if (p.pixel_stride == 0) return AMEDIA_ERROR_UNSUPPORTED;  // as on Android
    *pixelStride = p.pixel_stride;
    return AMEDIA_OK;
}

media_status_t AImage_getPlaneRowStride(const AImage* image, int plane, int32_t* rowStride) {
    if (image == nullptr || rowStride == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    andruna_image_plane p{};
    const media_status_t s = readPlane(image, plane, &p);
    if (s != AMEDIA_OK) return s;
    if (p.row_stride == 0) return AMEDIA_ERROR_UNSUPPORTED;
    *rowStride = p.row_stride;
    return AMEDIA_OK;
}

media_status_t AImage_getPlaneData(const AImage* image, int plane, uint8_t** data, int* length) {
    if (image == nullptr || data == nullptr || length == nullptr) {
        return AMEDIA_ERROR_INVALID_PARAMETER;
    }
    andruna_image_plane p{};
    const media_status_t s = readPlane(image, plane, &p);
    if (s != AMEDIA_OK) return s;
    *data = p.data;
    *length = int(p.bytes);
    return AMEDIA_OK;
}

media_status_t AImage_getHardwareBuffer(const AImage* image, AHardwareBuffer** buffer) {
    if (image == nullptr || buffer == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    *buffer = images()->hardware_buffer(image->image);
    return AMEDIA_OK;
}

}  // extern "C"
