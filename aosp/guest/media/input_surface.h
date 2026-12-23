// Andruna: an encoder's input surface (ADR 0258): pictures drawn into a
// Surface, converted to NV12 by the host and queued to a codec. Used by
// MediaCodec's natives (jni/media_codec.cpp) and the NDK's AMediaCodec.

#pragma once

#include <jni.h>
#include <stdint.h>

#include <memory>
#include <mutex>
#include <vector>

struct ANativeWindow;
struct andruna_input_picture;

namespace andruna_media {

// What an encoder takes.
struct InputLayout {
    int32_t width = 0, height = 0;
    int32_t stride = 0, slice_height = 0;
    bool bt709 = false, full_range = false;
};

class InputSurface {
public:
    // Null when this process has no buffer queues. A persistent surface has
    // no size until it gets a codec.
    static std::shared_ptr<InputSurface> create(int32_t width, int32_t height);
    ~InputSurface();

    // The producer end, with a reference for the caller.
    ANativeWindow* window() const;
    // An android.view.Surface of it, for Java.
    jobject object(JNIEnv* env) const;
    // The layout of an encoder's input format (andruna_codec_format).
    static InputLayout layoutOf(const std::vector<uint8_t>& format);
    // The codec (andruna_codec.h) pictures go to; none come before run(true).
    void attach(uint64_t codec, const InputLayout& layout);
    // When it returns no picture goes to the codec any more. The surface
    // stays (a persistent one gets another codec); pictures wait in it.
    void detach();
    void run(bool on);
    // MediaCodec.PARAMETER_KEY_SUSPEND and _OFFSET_TIME.
    void suspend(bool on);
    void offset(int64_t us);
    // For a recording: picture times count from `us` (CLOCK_MONOTONIC), and
    // earlier pictures are left out. Later calls (after a pause) move the
    // start on.
    void startAt(int64_t us);
    // MediaCodec.signalEndOfInputStream: later pictures are dropped. False
    // when there is no codec.
    bool endOfStream();

private:
    InputSurface() = default;
    static void picture(void* self, const andruna_input_picture* p);
    void take(const andruna_input_picture& p);

    void* view_ = nullptr;
    std::mutex mu_;
    uint64_t codec_ = 0;
    InputLayout layout_;
    int64_t last_ = INT64_MIN;
    int64_t offset_ = 0;
    bool suspended_ = false;
    bool ended_ = false;
    bool warned_ = false;
    std::vector<uint8_t> nv12_;
};

}  // namespace andruna_media
