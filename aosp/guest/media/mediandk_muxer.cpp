// Andruna: the NDK's AMediaMuxer on the host's MPEG-4 writer (ADR 0258;
// andruna_muxer.h). WebM, HEIF and Ogg files are not written:
// AMediaMuxer_new answers null for them, and appending to a file is not
// supported.

#include <fcntl.h>
#include <math.h>
#include <unistd.h>

#include <media/NdkMediaMuxer.h>

#include <memory>
#include <mutex>
#include <vector>

#include "andruna_muxer.h"
#include "mediandk_priv.h"

using namespace andruna_media;
using andruna_mediandk::fromMessage;
using andruna_mediandk::newFormat;
using andruna_mediandk::statusOf;

struct AMediaMuxer {
    std::mutex mu;
    uint64_t h = 0;
    int fd = -1;  // the muxer's own duplicate
    std::vector<Bytes> tracks;

    ~AMediaMuxer() {
        if (h) andruna_muxer_close(h);
        if (fd >= 0) close(fd);
    }

    // The status of a host call, once its writes are in the file.
    media_status_t written(int32_t r) {
        const int w = muxerFlush(h, fd);
        r = r < 0 ? r : w;
        if (r == 0) return AMEDIA_OK;
        return r == -EINVAL ? AMEDIA_ERROR_INVALID_OPERATION : statusOf(r);
    }
};

extern "C" {

AMediaMuxer* AMediaMuxer_new(int fd, OutputFormat format) {
    if (andruna_muxer_create == nullptr) return nullptr;
    auto m = std::make_unique<AMediaMuxer>();
    m->fd = fcntl(fd, F_DUPFD_CLOEXEC, 0);
    if (m->fd < 0 || andruna_muxer_create(uint32_t(format), &m->h) != 0) return nullptr;
    return m.release();
}

AMediaMuxer* AMediaMuxer_append(int, AppendMode) { return nullptr; }

media_status_t AMediaMuxer_delete(AMediaMuxer* m) {
    delete m;
    return AMEDIA_OK;
}

media_status_t AMediaMuxer_setLocation(AMediaMuxer* m, float latitude, float longitude) {
    if (m == nullptr || !isfinite(latitude) || !isfinite(longitude)) {
        return AMEDIA_ERROR_INVALID_PARAMETER;
    }
    std::lock_guard<std::mutex> g(m->mu);
    const auto fixed = [](float v) { return int32_t(lround(fmax(-1000., fmin(1000., v)) * 10000)); };
    return statusOf(andruna_muxer_set_location(m->h, fixed(latitude), fixed(longitude)));
}

media_status_t AMediaMuxer_setOrientationHint(AMediaMuxer* m, int degrees) {
    if (m == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    std::lock_guard<std::mutex> g(m->mu);
    return statusOf(andruna_muxer_set_rotation(m->h, degrees));
}

ssize_t AMediaMuxer_addTrack(AMediaMuxer* m, const AMediaFormat* format) {
    if (m == nullptr || format == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    android::sp<android::AMessage> message;
    android::AMediaFormat_getFormat(format, &message);
    const Bytes f = fromMessage(message);
    std::lock_guard<std::mutex> g(m->mu);
    const int32_t r = andruna_muxer_add_track(m->h, f.data(), uint32_t(f.size()));
    if (r < 0) return statusOf(r);
    m->tracks.push_back(f);
    return r;
}

media_status_t AMediaMuxer_start(AMediaMuxer* m) {
    if (m == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    std::lock_guard<std::mutex> g(m->mu);
    return m->written(andruna_muxer_start(m->h));
}

media_status_t AMediaMuxer_stop(AMediaMuxer* m) {
    if (m == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    std::lock_guard<std::mutex> g(m->mu);
    return m->written(andruna_muxer_stop(m->h));
}

media_status_t AMediaMuxer_writeSampleData(AMediaMuxer* m, size_t track, const uint8_t* data,
                                           const AMediaCodecBufferInfo* info) {
    if (m == nullptr || info == nullptr || info->offset < 0 || info->size < 0 ||
        (data == nullptr && info->size > 0)) {
        return AMEDIA_ERROR_INVALID_PARAMETER;
    }
    std::lock_guard<std::mutex> g(m->mu);
    if (track >= m->tracks.size()) return AMEDIA_ERROR_INVALID_PARAMETER;
    return m->written(andruna_muxer_write(m->h, uint32_t(track), data + info->offset,
                                          uint32_t(info->size), info->presentationTimeUs,
                                          info->flags));
}

ssize_t AMediaMuxer_getTrackCount(AMediaMuxer* m) {
    if (m == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    std::lock_guard<std::mutex> g(m->mu);
    return ssize_t(m->tracks.size());
}

AMediaFormat* AMediaMuxer_getTrackFormat(AMediaMuxer* m, size_t index) {
    if (m == nullptr) return nullptr;
    std::lock_guard<std::mutex> g(m->mu);
    return index < m->tracks.size() ? newFormat(m->tracks[index]) : nullptr;
}

}  // extern "C"
