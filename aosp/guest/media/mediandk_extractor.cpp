// Andruna: the NDK's AMediaExtractor and AMediaDataSource on the host's
// extractors (ADR 0198), with the return values of AOSP's
// NdkMediaExtractor.cpp and NdkMediaDataSource.cpp.

#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>

#include <android/log.h>
#include <media/NdkMediaExtractor.h>
#include <media/stagefright/foundation/ABuffer.h>

#include <mutex>
#include <string>
#include <vector>

#include "mediandk_priv.h"

using namespace andruna_media;
using android::ABuffer;
using android::AMessage;
using android::sp;

extern "C" jint JNI_GetCreatedJavaVMs(JavaVM** vms, jsize size, jsize* count);

// ---------------------------------------------------------------------
// Shared helpers (mediandk_priv.h)

namespace andruna_mediandk {

namespace {

constexpr const char* kCrop[4] = {"crop-left", "crop-top", "crop-right", "crop-bottom"};

template <typename T>
T le(const Bytes& b) {
    T v{};
    memcpy(&v, b.data(), b.size() < sizeof(T) ? b.size() : sizeof(T));
    return v;
}

}  // namespace

sp<AMessage> toMessage(const Bytes& format) {
    sp<AMessage> m = new AMessage;
    int32_t crop[4] = {};
    unsigned cropSeen = 0;
    for (const Entry& e : parseFormat(format.data(), format.size())) {
        bool isCrop = false;
        for (unsigned i = 0; i < 4 && e.type == ANDRUNA_FORMAT_INT; ++i) {
            if (e.key != kCrop[i]) continue;
            crop[i] = le<int32_t>(e.value);
            cropSeen |= 1u << i;
            isCrop = true;
        }
        if (isCrop) continue;
        const char* key = e.key.c_str();
        switch (e.type) {
            case ANDRUNA_FORMAT_INT: m->setInt32(key, le<int32_t>(e.value)); break;
            case ANDRUNA_FORMAT_LONG: m->setInt64(key, le<int64_t>(e.value)); break;
            case ANDRUNA_FORMAT_FLOAT: m->setFloat(key, le<float>(e.value)); break;
            case ANDRUNA_FORMAT_STRING:
                m->setString(key, reinterpret_cast<const char*>(e.value.data()),
                             ssize_t(e.value.size()));
                break;
            case ANDRUNA_FORMAT_BYTES:
                m->setBuffer(key, ABuffer::CreateAsCopy(e.value.data(), e.value.size()));
                break;
            default: break;
        }
    }
    if (cropSeen == 0xf) m->setRect("crop", crop[0], crop[1], crop[2], crop[3]);
    return m;
}

Bytes fromMessage(const sp<AMessage>& m) {
    Bytes out;
    for (size_t i = 0; i < m->countEntries(); ++i) {
        AMessage::Type type;
        const char* key = m->getEntryNameAt(i, &type);
        switch (type) {
            case AMessage::kTypeInt32: {
                int32_t v;
                if (m->findInt32(key, &v)) putInt(out, key, v);
                break;
            }
            case AMessage::kTypeInt64: {
                int64_t v;
                if (m->findInt64(key, &v)) putLong(out, key, v);
                break;
            }
            case AMessage::kTypeSize: {
                size_t v;
                if (m->findSize(key, &v)) putLong(out, key, int64_t(v));
                break;
            }
            case AMessage::kTypeFloat: {
                float v;
                if (m->findFloat(key, &v)) putFloat(out, key, v);
                break;
            }
            case AMessage::kTypeDouble: {
                double v;
                if (m->findDouble(key, &v)) putFloat(out, key, float(v));
                break;
            }
            case AMessage::kTypeString: {
                android::AString v;
                if (m->findString(key, &v)) putString(out, key, v.c_str());
                break;
            }
            case AMessage::kTypeBuffer: {
                sp<ABuffer> v;
                if (m->findBuffer(key, &v) && v != nullptr) putBytes(out, key, v->data(), v->size());
                break;
            }
            case AMessage::kTypeRect: {
                int32_t v[4];
                if (strcmp(key, "crop") == 0 && m->findRect(key, &v[0], &v[1], &v[2], &v[3])) {
                    for (int k = 0; k < 4; ++k) putInt(out, kCrop[k], v[k]);
                }
                break;
            }
            default: break;
        }
    }
    return out;
}

AMediaFormat* newFormat(const Bytes& format) {
    sp<AMessage> m = toMessage(format);
    return android::AMediaFormat_fromMsg(&m);
}

media_status_t statusOf(int32_t error) {
    switch (error) {
        case 0: return AMEDIA_OK;
        case -EOPNOTSUPP:
        case -ENOSYS: return AMEDIA_ERROR_UNSUPPORTED;
        case -EBADMSG: return AMEDIA_ERROR_MALFORMED;
        case -EIO: return AMEDIA_ERROR_IO;
        case -ENOMEM: return AMEDIACODEC_ERROR_INSUFFICIENT_RESOURCE;
        default: return AMEDIA_ERROR_UNKNOWN;
    }
}

bool haveVm() {
    static const bool have = [] {
        JavaVM* vm = nullptr;
        jsize n = 0;
        if (JNI_GetCreatedJavaVMs(&vm, 1, &n) != JNI_OK || n < 1) return false;
        setVm(vm);
        return true;
    }();
    return have;
}

}  // namespace andruna_mediandk

// ---------------------------------------------------------------------
// AMediaDataSource

struct AMediaDataSource {
    void* userdata = nullptr;
    AMediaDataSourceReadAt readAt = nullptr;
    AMediaDataSourceGetSize getSize = nullptr;
    AMediaDataSourceClose close = nullptr;
    AMediaDataSourceGetAvailableSize getAvailableSize = nullptr;
    // newUri: the source its callbacks read.
    std::shared_ptr<Source> uri;
};

namespace {

// The app's callbacks, copied when the source is set as AOSP does: the app
// may delete its AMediaDataSource afterwards.
class NdkSource : public Source {
public:
    explicit NdkSource(const AMediaDataSource& s) : s_(s) {}
    int64_t size() override {
        if (s_.getSize == nullptr) return -EOPNOTSUPP;
        const ssize_t n = s_.getSize(s_.userdata);
        // Unknown sizes (-1) are not supported by the extractor.
        return n < 0 ? -EOPNOTSUPP : n;
    }
    int64_t readAt(uint64_t offset, void* buf, size_t len) override {
        if (s_.readAt == nullptr) return -EIO;
        size_t done = 0;
        while (done < len) {
            const ssize_t n = s_.readAt(s_.userdata, off64_t(offset + done),
                                        static_cast<uint8_t*>(buf) + done, len - done);
            if (n < 0) return done > 0 ? int64_t(done) : -EIO;
            if (n == 0) break;
            done += size_t(n);
        }
        return int64_t(done);
    }

private:
    AMediaDataSource s_;
};

}  // namespace

std::unique_ptr<Source> andruna_mediandk::sourceOf(AMediaDataSource* s) {
    if (s == nullptr || s->readAt == nullptr || s->userdata == nullptr) return nullptr;
    return std::make_unique<NdkSource>(*s);
}

extern "C" {

AMediaDataSource* AMediaDataSource_new() { return new AMediaDataSource(); }

AMediaDataSource* AMediaDataSource_newUri(const char* uri, int numheaders,
                                          const char* const* key_values) {
    if (uri == nullptr) return nullptr;
    std::vector<std::pair<std::string, std::string>> headers;
    for (int i = 0; i < numheaders; ++i) {
        headers.emplace_back(key_values[i * 2], key_values[i * 2 + 1]);
    }
    const bool http = strncmp(uri, "http://", 7) == 0 || strncmp(uri, "https://", 8) == 0;
    if (http && !andruna_mediandk::haveVm()) return nullptr;
    std::shared_ptr<Source> source = uriSource(nullptr, uri, headers);
    if (!source || source->size() < 0) return nullptr;
    auto* s = new AMediaDataSource();
    s->uri = source;
    s->userdata = source.get();
    s->readAt = [](void* u, off64_t offset, void* buffer, size_t size) -> ssize_t {
        if (offset < 0) return -1;
        const int64_t n = static_cast<Source*>(u)->readAt(uint64_t(offset), buffer, size);
        return n < 0 ? -1 : ssize_t(n);
    };
    s->getSize = [](void* u) -> ssize_t { return ssize_t(static_cast<Source*>(u)->size()); };
    s->getAvailableSize = [](void* u, off64_t offset) -> ssize_t {
        const int64_t size = static_cast<Source*>(u)->size();
        return offset < 0 || offset > size ? -1 : ssize_t(size - offset);
    };
    s->close = [](void*) {};
    return s;
}

void AMediaDataSource_delete(AMediaDataSource* s) { delete s; }
void AMediaDataSource_setUserdata(AMediaDataSource* s, void* userdata) { s->userdata = userdata; }
void AMediaDataSource_setReadAt(AMediaDataSource* s, AMediaDataSourceReadAt fn) { s->readAt = fn; }
void AMediaDataSource_setGetSize(AMediaDataSource* s, AMediaDataSourceGetSize fn) { s->getSize = fn; }
void AMediaDataSource_setClose(AMediaDataSource* s, AMediaDataSourceClose fn) { s->close = fn; }
void AMediaDataSource_setGetAvailableSize(AMediaDataSource* s, AMediaDataSourceGetAvailableSize fn) {
    s->getAvailableSize = fn;
}
void AMediaDataSource_close(AMediaDataSource* s) {
    if (s->close != nullptr) s->close(s->userdata);
}

}  // extern "C"

// ---------------------------------------------------------------------
// AMediaExtractor

struct AMediaExtractor {
    std::mutex mu;
    uint64_t h = 0;
    std::unique_ptr<Source> src;
    std::vector<uint8_t> pssh;

    ~AMediaExtractor() { close(); }

    void close() {
        if (h) andruna_extractor_close(h);
        h = 0;
        src.reset();
        pssh.clear();
    }

    media_status_t open(std::unique_ptr<Source> source) {
        if (!andruna_codec_available()) return AMEDIA_ERROR_UNSUPPORTED;
        if (!source) return AMEDIA_ERROR_UNKNOWN;
        std::lock_guard<std::mutex> g(mu);
        if (h) return AMEDIA_ERROR_UNKNOWN;  // as AOSP: one source per extractor
        const int64_t size = source->size();
        if (size < 0) return andruna_mediandk::statusOf(int32_t(size));
        if (size == 0) return AMEDIA_ERROR_UNKNOWN;
        int32_t r = andruna_extractor_create(size, &h);
        if (r != 0) {
            h = 0;
            return andruna_mediandk::statusOf(r);
        }
        src = std::move(source);
        r = run(ANDRUNA_EXTRACTOR_OPEN, 0);
        if (r != 0) {
            __android_log_print(ANDROID_LOG_WARN, "NdkMediaExtractor",
                                "no extractor for the data (%d)", r);
            close();
            return andruna_mediandk::statusOf(r);
        }
        return AMEDIA_OK;
    }

    int32_t run(uint32_t op, int64_t arg) {
        return h ? extractorRun(h, op, arg, src.get()) : -EINVAL;
    }

    // The current sample, read when needed; false at the end or on an
    // error.
    bool current(andruna_media_sample& s) {
        if (run(ANDRUNA_EXTRACTOR_PEEK, 0) != 0) return false;
        s = {};
        s.size = sizeof(s);
        return andruna_extractor_sample(h, &s) == 0;
    }

    Bytes format(int32_t track) {
        const int32_t n = h ? andruna_extractor_format(h, track, nullptr, 0) : -1;
        Bytes f(size_t(n > 0 ? n : 0));
        if (n > 0) andruna_extractor_format(h, track, f.data(), uint32_t(f.size()));
        return f;
    }
};

extern "C" {

AMediaExtractor* AMediaExtractor_new() { return new AMediaExtractor(); }

media_status_t AMediaExtractor_delete(AMediaExtractor* x) {
    delete x;
    return AMEDIA_OK;
}

media_status_t AMediaExtractor_setDataSourceFd(AMediaExtractor* x, int fd, off64_t offset,
                                               off64_t length) {
    // MediaExtractor's way to say "to the end of the file" is a very large
    // length.
    return x->open(fdSource(fd, offset, length >= (int64_t(1) << 50) ? -1 : length));
}

media_status_t AMediaExtractor_setDataSource(AMediaExtractor* x, const char* location) {
    if (location == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    const bool http =
            strncmp(location, "http://", 7) == 0 || strncmp(location, "https://", 8) == 0;
    if (http && !andruna_mediandk::haveVm()) return AMEDIA_ERROR_UNSUPPORTED;
    return x->open(uriSource(nullptr, location, {}));
}

media_status_t AMediaExtractor_setDataSourceCustom(AMediaExtractor* x, AMediaDataSource* src) {
    return x->open(andruna_mediandk::sourceOf(src));
}

size_t AMediaExtractor_getTrackCount(AMediaExtractor* x) {
    std::lock_guard<std::mutex> g(x->mu);
    const int32_t n = x->h ? andruna_extractor_track_count(x->h) : 0;
    return n > 0 ? size_t(n) : 0;
}

AMediaFormat* AMediaExtractor_getTrackFormat(AMediaExtractor* x, size_t idx) {
    std::lock_guard<std::mutex> g(x->mu);
    return andruna_mediandk::newFormat(idx > INT32_MAX ? Bytes() : x->format(int32_t(idx)));
}

AMediaFormat* AMediaExtractor_getFileFormat(AMediaExtractor* x) {
    std::lock_guard<std::mutex> g(x->mu);
    return andruna_mediandk::newFormat(x->format(-1));
}

media_status_t AMediaExtractor_selectTrack(AMediaExtractor* x, size_t idx) {
    std::lock_guard<std::mutex> g(x->mu);
    return andruna_mediandk::statusOf(x->run(ANDRUNA_EXTRACTOR_SELECT, int64_t(idx)));
}

media_status_t AMediaExtractor_unselectTrack(AMediaExtractor* x, size_t idx) {
    std::lock_guard<std::mutex> g(x->mu);
    return andruna_mediandk::statusOf(x->run(ANDRUNA_EXTRACTOR_UNSELECT, int64_t(idx)));
}

// Every mode goes to the sync sample at or before the time (quality debt:
// the next and the closest sync sample).
media_status_t AMediaExtractor_seekTo(AMediaExtractor* x, int64_t seekPosUs, SeekMode) {
    std::lock_guard<std::mutex> g(x->mu);
    return andruna_mediandk::statusOf(x->run(ANDRUNA_EXTRACTOR_SEEK, seekPosUs));
}

bool AMediaExtractor_advance(AMediaExtractor* x) {
    std::lock_guard<std::mutex> g(x->mu);
    if (x->run(ANDRUNA_EXTRACTOR_ADVANCE, 0) != 0) return false;
    andruna_media_sample s{};
    s.size = sizeof(s);
    return andruna_extractor_sample(x->h, &s) == 0;
}

ssize_t AMediaExtractor_readSampleData(AMediaExtractor* x, uint8_t* buffer, size_t capacity) {
    std::lock_guard<std::mutex> g(x->mu);
    andruna_media_sample s;
    if (!x->current(s) || s.bytes > capacity) return -1;
    const int64_t n = andruna_extractor_sample_data(x->h, buffer, capacity);
    return n < 0 ? -1 : ssize_t(n);
}

ssize_t AMediaExtractor_getSampleSize(AMediaExtractor* x) {
    std::lock_guard<std::mutex> g(x->mu);
    andruna_media_sample s;
    return x->current(s) ? ssize_t(s.bytes) : -1;
}

uint32_t AMediaExtractor_getSampleFlags(AMediaExtractor* x) {
    std::lock_guard<std::mutex> g(x->mu);
    andruna_media_sample s;
    return x->current(s) ? uint32_t(s.flags) : uint32_t(-1);
}

int AMediaExtractor_getSampleTrackIndex(AMediaExtractor* x) {
    std::lock_guard<std::mutex> g(x->mu);
    andruna_media_sample s;
    return x->current(s) ? s.track : -1;
}

int64_t AMediaExtractor_getSampleTime(AMediaExtractor* x) {
    std::lock_guard<std::mutex> g(x->mu);
    andruna_media_sample s;
    return x->current(s) ? s.time_us : -1;
}

media_status_t AMediaExtractor_getSampleFormat(AMediaExtractor* x, AMediaFormat* fmt) {
    if (fmt == nullptr) return AMEDIA_ERROR_INVALID_PARAMETER;
    std::lock_guard<std::mutex> g(x->mu);
    andruna_media_sample s;
    if (!x->current(s)) return AMEDIA_ERROR_END_OF_STREAM;
    AMediaFormat_clear(fmt);
    AMediaFormat_setInt32(fmt, AMEDIAFORMAT_KEY_TRACK_INDEX, s.track);
    const std::string mime = formatString(x->format(s.track), "mime");
    if (!mime.empty()) AMediaFormat_setString(fmt, AMEDIAFORMAT_KEY_MIME, mime.c_str());
    return AMEDIA_OK;
}

// Sources are read when a sample is asked for: nothing is cached ahead.
int64_t AMediaExtractor_getCachedDuration(AMediaExtractor*) { return -1; }

PsshInfo* AMediaExtractor_getPsshInfo(AMediaExtractor* x) {
    std::lock_guard<std::mutex> g(x->mu);
    if (!x->pssh.empty()) return reinterpret_cast<PsshInfo*>(x->pssh.data());
    Bytes data;
    const Bytes f = x->format(-1);
    for (const Entry& e : parseFormat(f.data(), f.size())) {
        if (e.key == "pssh" && e.type == ANDRUNA_FORMAT_BYTES) data = e.value;
    }
    // Entries of a UUID (16 bytes), a length (4) and that much data.
    struct Found {
        size_t at;
        uint32_t len;
    };
    std::vector<Found> found;
    size_t total = 0;
    for (size_t p = 0; p < data.size();) {
        uint32_t len;
        if (data.size() - p < 20) return nullptr;
        memcpy(&len, data.data() + p + 16, 4);
        if (data.size() - p - 20 < len) return nullptr;
        found.push_back({p, len});
        total += len;
        p += 20 + size_t(len);
    }
    if (found.empty()) return nullptr;
    const size_t table = sizeof(PsshInfo) + found.size() * sizeof(PsshEntry);
    x->pssh.assign(table + total, 0);
    auto* info = reinterpret_cast<PsshInfo*>(x->pssh.data());
    info->numentries = found.size();
    uint8_t* to = x->pssh.data() + table;
    for (size_t i = 0; i < found.size(); ++i) {
        PsshEntry& e = info->entries[i];
        memcpy(e.uuid, data.data() + found[i].at, 16);
        e.datalen = found[i].len;
        e.data = to;
        memcpy(to, data.data() + found[i].at + 20, found[i].len);
        to += found[i].len;
    }
    return info;
}

// Encrypted samples are not read (no DRM plugins), so none has one.
AMediaCodecCryptoInfo* AMediaExtractor_getSampleCryptoInfo(AMediaExtractor*) { return nullptr; }

}  // extern "C"
