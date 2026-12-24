/*
 * libui's allocator and mapper back end in Andruna (ADR 0062, ADR 0072, ADR
 * 0278): graphic buffers are Direct3D 11 textures or memory of the host's
 * buffer table (andruna/gralloc.h). GraphicBufferMapper and GraphicBufferAllocator
 * select it under ANDRUNA (patches/frameworks/native) in place of the
 * HIDL and AIDL gralloc HAL clients (Gralloc2 to Gralloc5).
 */

#pragma once

#include <ui/Gralloc.h>

#include <memory>

namespace android {

class AndrunaGrallocMapper final : public GrallocMapper {
public:
    bool isLoaded() const override { return true; }

    std::string dumpBuffer(buffer_handle_t bufferHandle, bool less) const override;

    status_t importBuffer(const native_handle_t* rawHandle,
                          buffer_handle_t* outBufferHandle) const override;

    void freeBuffer(buffer_handle_t bufferHandle) const override;

    status_t validateBufferSize(buffer_handle_t bufferHandle, uint32_t width, uint32_t height,
                                android::PixelFormat format, uint32_t layerCount, uint64_t usage,
                                uint32_t stride) const override;

    void getTransportSize(buffer_handle_t bufferHandle, uint32_t* outNumFds,
                          uint32_t* outNumInts) const override;

    status_t lock(buffer_handle_t bufferHandle, uint64_t usage, const Rect& bounds,
                  int acquireFence, void** outData, int32_t* outBytesPerPixel,
                  int32_t* outBytesPerStride) const override;

    status_t lock(buffer_handle_t bufferHandle, uint64_t usage, const Rect& bounds,
                  int acquireFence, android_ycbcr* ycbcr) const override;

    int unlock(buffer_handle_t bufferHandle) const override;

    status_t isSupported(uint32_t width, uint32_t height, android::PixelFormat format,
                         uint32_t layerCount, uint64_t usage, bool* outSupported) const override;

    status_t getBufferId(buffer_handle_t bufferHandle, uint64_t* outBufferId) const override;
    status_t getWidth(buffer_handle_t bufferHandle, uint64_t* outWidth) const override;
    status_t getHeight(buffer_handle_t bufferHandle, uint64_t* outHeight) const override;
    status_t getLayerCount(buffer_handle_t bufferHandle, uint64_t* outLayerCount) const override;
    status_t getPixelFormatRequested(buffer_handle_t bufferHandle,
                                     ui::PixelFormat* outPixelFormatRequested) const override;
    status_t getUsage(buffer_handle_t bufferHandle, uint64_t* outUsage) const override;
    status_t getAllocationSize(buffer_handle_t bufferHandle,
                               uint64_t* outAllocationSize) const override;
    status_t getProtectedContent(buffer_handle_t bufferHandle,
                                 uint64_t* outProtectedContent) const override;
    status_t getStride(buffer_handle_t bufferHandle, uint32_t* outStride) const override;

    // Marks a freshly allocated handle as not imported yet: its first import
    // takes over the allocation's reference instead of adding one.
    void adoptOnImport(uint64_t id) const;
};

class AndrunaGrallocAllocator final : public GrallocAllocator {
public:
    explicit AndrunaGrallocAllocator(const GrallocMapper& mapper);

    bool isLoaded() const override { return true; }

    std::string dumpDebugInfo(bool less) const override;

    status_t allocate(std::string requestorName, uint32_t width, uint32_t height,
                      PixelFormat format, uint32_t layerCount, uint64_t usage,
                      uint32_t* outStride, buffer_handle_t* outBufferHandles,
                      bool importBuffers) const override;

private:
    const AndrunaGrallocMapper& mMapper;
};

} // namespace android
