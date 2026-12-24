/*
 * libui's allocator and mapper back end in Andruna (ADR 0062, ADR 0072,
 * ADR 0278).
 * See AndrunaGralloc.h and andruna/gralloc.h.
 */

#define LOG_TAG "AndrunaGralloc"

#include "AndrunaGralloc.h"

#include <andruna/gralloc.h>
#include <android-base/stringprintf.h>
#include <cutils/native_handle.h>
#include <inttypes.h>
#include <log/log.h>
#include <ui/PixelFormat.h>
#include <unistd.h>

#include <mutex>
#include <set>

namespace android {

namespace {

// The description an Andruna handle carries, or nullopt for a handle that
// is not one (a foreign handle cannot be imported here).
struct HandleInfo {
    uint64_t id;
    uint32_t width, height, stride, layers, bytes;
    int32_t format;
    uint64_t usage;
};

bool readHandle(const native_handle_t* h, HandleInfo* out) {
    if (h == nullptr || h->numFds != 0 || h->numInts < ANDRUNA_GRALLOC_HANDLE_INTS) return false;
    const int* d = &h->data[h->numFds];
    if (d[ANDRUNA_GRALLOC_INT_MAGIC] != ANDRUNA_GRALLOC_MAGIC) return false;
    out->id = static_cast<uint32_t>(d[ANDRUNA_GRALLOC_INT_ID_LO]) |
            (static_cast<uint64_t>(static_cast<uint32_t>(d[ANDRUNA_GRALLOC_INT_ID_HI])) << 32);
    out->width = static_cast<uint32_t>(d[ANDRUNA_GRALLOC_INT_WIDTH]);
    out->height = static_cast<uint32_t>(d[ANDRUNA_GRALLOC_INT_HEIGHT]);
    out->format = d[ANDRUNA_GRALLOC_INT_FORMAT];
    out->usage = static_cast<uint32_t>(d[ANDRUNA_GRALLOC_INT_USAGE_LO]) |
            (static_cast<uint64_t>(static_cast<uint32_t>(d[ANDRUNA_GRALLOC_INT_USAGE_HI])) << 32);
    out->stride = static_cast<uint32_t>(d[ANDRUNA_GRALLOC_INT_STRIDE]);
    out->layers = static_cast<uint32_t>(d[ANDRUNA_GRALLOC_INT_LAYERS]);
    out->bytes = static_cast<uint32_t>(d[ANDRUNA_GRALLOC_INT_BYTES]);
    return true;
}

// The bytes per pixel, or -1 for the formats that have no such number.
int32_t pixelSize(int32_t format) {
    switch (format) {
        case HAL_PIXEL_FORMAT_IMPLEMENTATION_DEFINED:  // RGBA_8888
            return 4;
        case HAL_PIXEL_FORMAT_Y8:
        case HAL_PIXEL_FORMAT_BLOB:
            return 1;
        case HAL_PIXEL_FORMAT_Y16:
        case HAL_PIXEL_FORMAT_RAW16:
            return 2;
        default: {
            const uint32_t bpp = bytesPerPixel(format);
            return bpp == 0 ? -1 : static_cast<int32_t>(bpp);
        }
    }
}

native_handle_t* makeHandle(const andruna_gralloc_info& i) {
    native_handle_t* h = native_handle_create(0, ANDRUNA_GRALLOC_HANDLE_INTS);
    if (h == nullptr) return nullptr;
    int* d = h->data;
    d[ANDRUNA_GRALLOC_INT_MAGIC] = ANDRUNA_GRALLOC_MAGIC;
    d[ANDRUNA_GRALLOC_INT_ID_LO] = static_cast<int>(i.id & 0xffffffffu);
    d[ANDRUNA_GRALLOC_INT_ID_HI] = static_cast<int>(i.id >> 32);
    d[ANDRUNA_GRALLOC_INT_WIDTH] = static_cast<int>(i.width);
    d[ANDRUNA_GRALLOC_INT_HEIGHT] = static_cast<int>(i.height);
    d[ANDRUNA_GRALLOC_INT_FORMAT] = i.format;
    d[ANDRUNA_GRALLOC_INT_USAGE_LO] = static_cast<int>(i.usage & 0xffffffffu);
    d[ANDRUNA_GRALLOC_INT_USAGE_HI] = static_cast<int>(i.usage >> 32);
    d[ANDRUNA_GRALLOC_INT_STRIDE] = static_cast<int>(i.stride);
    d[ANDRUNA_GRALLOC_INT_LAYERS] = static_cast<int>(i.layers);
    d[ANDRUNA_GRALLOC_INT_BYTES] = static_cast<int>(i.bytes);
    return h;
}

// Ids allocated as raw handles (importBuffers false) that no import has
// claimed yet.
std::mutex sUnclaimedLock;
std::set<uint64_t> sUnclaimed;

} // namespace

std::string AndrunaGrallocMapper::dumpBuffer(buffer_handle_t bufferHandle, bool) const {
    HandleInfo i;
    if (!readHandle(bufferHandle, &i)) return "not an Andruna buffer\n";
    return base::StringPrintf("Andruna buffer %" PRIu64 ": %ux%u (stride %u) format %#x usage %#"
                              PRIx64 " layers %u, %u bytes\n",
                              i.id, i.width, i.height, i.stride, i.format, i.usage, i.layers,
                              i.bytes);
}

void AndrunaGrallocMapper::adoptOnImport(uint64_t id) const {
    std::lock_guard l(sUnclaimedLock);
    sUnclaimed.insert(id);
}

status_t AndrunaGrallocMapper::importBuffer(const native_handle_t* rawHandle,
                                            buffer_handle_t* outBufferHandle) const {
    HandleInfo i;
    if (!readHandle(rawHandle, &i)) return BAD_VALUE;
    bool adopted;
    {
        std::lock_guard l(sUnclaimedLock);
        adopted = sUnclaimed.erase(i.id) > 0;
    }
    if (!adopted) {
        status_t r = andruna_gralloc_retain(i.id);
        if (r != 0) return BAD_VALUE;
    }
    native_handle_t* h = native_handle_clone(rawHandle);
    if (h == nullptr) {
        andruna_gralloc_release(i.id);
        return NO_MEMORY;
    }
    *outBufferHandle = h;
    return NO_ERROR;
}

void AndrunaGrallocMapper::freeBuffer(buffer_handle_t bufferHandle) const {
    HandleInfo i;
    if (readHandle(bufferHandle, &i)) andruna_gralloc_release(i.id);
    native_handle_t* h = const_cast<native_handle_t*>(bufferHandle);
    native_handle_close(h);
    native_handle_delete(h);
}

status_t AndrunaGrallocMapper::validateBufferSize(buffer_handle_t bufferHandle, uint32_t width,
                                                  uint32_t height, android::PixelFormat format,
                                                  uint32_t layerCount, uint64_t usage,
                                                  uint32_t stride) const {
    HandleInfo i;
    if (!readHandle(bufferHandle, &i)) return BAD_VALUE;
    if (i.width < width || i.height < height || i.format != format || i.layers < layerCount ||
        i.stride < stride || (usage & ~i.usage) != 0) {
        return BAD_VALUE;
    }
    return NO_ERROR;
}

void AndrunaGrallocMapper::getTransportSize(buffer_handle_t bufferHandle, uint32_t* outNumFds,
                                            uint32_t* outNumInts) const {
    *outNumFds = 0;
    *outNumInts = bufferHandle ? static_cast<uint32_t>(bufferHandle->numInts) : 0;
}

status_t AndrunaGrallocMapper::lock(buffer_handle_t bufferHandle, uint64_t usage,
                                    const Rect& bounds, int acquireFence, void** outData,
                                    int32_t* outBytesPerPixel, int32_t* outBytesPerStride) const {
    // No buffer of Andruna's carries a fence (ADR 0062); one handed in is
    // owned by the callee and closed.
    if (acquireFence >= 0) close(acquireFence);
    HandleInfo i;
    if (!readHandle(bufferHandle, &i)) return BAD_VALUE;
    void* data = nullptr;
    status_t r = andruna_gralloc_lock(i.id, usage, bounds.left, bounds.top, bounds.width(),
                                      bounds.height(), &data);
    if (r != 0) return r;
    const int32_t bpp = pixelSize(i.format);
    if (outData) *outData = data;
    if (outBytesPerPixel) *outBytesPerPixel = bpp;
    if (outBytesPerStride) {
        *outBytesPerStride = bpp > 0 ? bpp * static_cast<int32_t>(i.stride) : -1;
    }
    return NO_ERROR;
}

// The planes are where buffer.rs (memory_layout) has them.
status_t AndrunaGrallocMapper::lock(buffer_handle_t bufferHandle, uint64_t usage,
                                    const Rect& bounds, int acquireFence,
                                    android_ycbcr* ycbcr) const {
    if (acquireFence >= 0) close(acquireFence);
    HandleInfo i;
    if (!readHandle(bufferHandle, &i)) return BAD_VALUE;
    const bool p010 = i.format == HAL_PIXEL_FORMAT_YCBCR_P010;
    const bool crFirst = i.format == HAL_PIXEL_FORMAT_YCrCb_420_SP;
    const bool planar = i.format == HAL_PIXEL_FORMAT_YV12;
    if (!p010 && !crFirst && !planar && i.format != HAL_PIXEL_FORMAT_YCbCr_420_888) {
        return BAD_VALUE;
    }
    void* data = nullptr;
    status_t r = andruna_gralloc_lock(i.id, usage, bounds.left, bounds.top, bounds.width(),
                                      bounds.height(), &data);
    if (r != 0) return r;
    uint8_t* y = static_cast<uint8_t*>(data);
    const size_t sample = p010 ? 2 : 1;
    uint8_t* chroma = y + sample * i.stride * i.height;
    *ycbcr = {};
    ycbcr->y = y;
    ycbcr->ystride = sample * i.stride;
    if (planar) {
        ycbcr->cstride = (i.stride / 2 + 15) & ~size_t{15};
        ycbcr->chroma_step = 1;
        ycbcr->cr = chroma;
        ycbcr->cb = chroma + ycbcr->cstride * ((i.height + 1) / 2);
    } else {
        ycbcr->cstride = ycbcr->ystride;
        ycbcr->chroma_step = 2 * sample;
        ycbcr->cb = crFirst ? chroma + 1 : chroma;
        ycbcr->cr = crFirst ? chroma : chroma + sample;
    }
    return NO_ERROR;
}

int AndrunaGrallocMapper::unlock(buffer_handle_t bufferHandle) const {
    HandleInfo i;
    if (readHandle(bufferHandle, &i)) {
        int r = andruna_gralloc_unlock(i.id);
        if (r != 0) ALOGE("unlock of buffer %" PRIu64 " failed: %d", i.id, r);
    }
    // The release fence: none, the copy back is ordered on the device.
    return -1;
}

status_t AndrunaGrallocMapper::isSupported(uint32_t width, uint32_t height,
                                           android::PixelFormat format, uint32_t layerCount,
                                           uint64_t usage, bool* outSupported) const {
    *outSupported = andruna_gralloc_check(width, height, format, usage, layerCount) == 0;
    return NO_ERROR;
}

#define ANDRUNA_GETTER(name, type, expr)                                       \
    status_t AndrunaGrallocMapper::name(buffer_handle_t h, type* out) const { \
        HandleInfo i;                                                          \
        if (!readHandle(h, &i)) return BAD_VALUE;                              \
        *out = (expr);                                                         \
        return NO_ERROR;                                                       \
    }

ANDRUNA_GETTER(getBufferId, uint64_t, i.id)
ANDRUNA_GETTER(getWidth, uint64_t, i.width)
ANDRUNA_GETTER(getHeight, uint64_t, i.height)
ANDRUNA_GETTER(getLayerCount, uint64_t, i.layers)
ANDRUNA_GETTER(getPixelFormatRequested, ui::PixelFormat, static_cast<ui::PixelFormat>(i.format))
ANDRUNA_GETTER(getUsage, uint64_t, i.usage)
ANDRUNA_GETTER(getAllocationSize, uint64_t, i.bytes)
ANDRUNA_GETTER(getProtectedContent, uint64_t, 0)
ANDRUNA_GETTER(getStride, uint32_t, i.stride)

#undef ANDRUNA_GETTER

AndrunaGrallocAllocator::AndrunaGrallocAllocator(const GrallocMapper& mapper)
      : mMapper(static_cast<const AndrunaGrallocMapper&>(mapper)) {}

std::string AndrunaGrallocAllocator::dumpDebugInfo(bool) const {
    return "Andruna gralloc: Direct3D 11 textures on ANGLE's device and buffers in memory (ADR "
           "0062, ADR 0278)\n";
}

status_t AndrunaGrallocAllocator::allocate(std::string /*requestorName*/, uint32_t width,
                                           uint32_t height, PixelFormat format,
                                           uint32_t layerCount, uint64_t usage,
                                           uint32_t* outStride, buffer_handle_t* outBufferHandles,
                                           bool importBuffers) const {
    andruna_gralloc_info info{};
    int r = andruna_gralloc_allocate(width, height, format, usage, layerCount, &info);
    if (r != 0) return r;
    native_handle_t* h = makeHandle(info);
    if (h == nullptr) {
        andruna_gralloc_release(info.id);
        return NO_MEMORY;
    }
    // An imported handle owns the allocation's reference; a raw one hands it
    // to its first import.
    if (!importBuffers) mMapper.adoptOnImport(info.id);
    *outStride = info.stride;
    outBufferHandles[0] = h;
    return NO_ERROR;
}

} // namespace android
