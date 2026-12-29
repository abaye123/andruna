// Andruna: what libmedia_jni.so's natives share (ADR 0150): formats
// between the host's flat form and Java maps, the app's media sources
// (file descriptors, paths, MediaDataSource, HTTP over the app's own
// java.net), the read pump of the host's extractor, and video output to a
// Surface.

#pragma once

#include <jni.h>
#include <stdint.h>

#include <atomic>
#include <memory>
#include <string>
#include <vector>

#include "andruna_codec.h"

struct andruna_pictures;  // ../view/andruna_pictures.h

namespace andruna_media {

using Bytes = std::vector<uint8_t>;

// One entry of a host format.
struct Entry {
    uint8_t type;
    std::string key;
    Bytes value;
};

std::vector<Entry> parseFormat(const uint8_t* data, size_t len);
void putInt(Bytes& out, const char* key, int32_t v);
void putLong(Bytes& out, const char* key, int64_t v);
void putFloat(Bytes& out, const char* key, float v);
void putString(Bytes& out, const char* key, const std::string& v);
void putBytes(Bytes& out, const char* key, const uint8_t* v, size_t len);
// The int (or long, float) value of a key, or `fallback`.
int64_t formatInt(const Bytes& format, const char* key, int64_t fallback);
std::string formatString(const Bytes& format, const char* key);

// A Java HashMap<String, Object> of a host format (Integer, Long, Float,
// String, ByteBuffer values), as MediaFormat's maps hold them.
jobject formatToMap(JNIEnv* env, const Bytes& format);
// The host format of MediaFormat's keys and values (configure).
bool arraysToFormat(JNIEnv* env, jobjectArray keys, jobjectArray values, Bytes& out);

// A direct ByteBuffer over native memory, in native byte order.
jobject directBuffer(JNIEnv* env, void* data, int64_t capacity);

// Throws an exception of `cls` with a message.
void throwIt(JNIEnv* env, const char* cls, const char* msg);

// The app's data, read at offsets.
class Source {
public:
    virtual ~Source() = default;
    // Bytes in the source, or a negative errno.
    virtual int64_t size() = 0;
    // Bytes read (0 at the end), or a negative errno.
    virtual int64_t readAt(uint64_t offset, void* buf, size_t len) = 0;
    // Its user ended while it read: the rest is not asked for.
    std::atomic<bool> ended{false};
};

// A range of a file descriptor (duplicated); length < 0: to the end.
std::unique_ptr<Source> fdSource(int fd, int64_t offset, int64_t length);
// A local path or file:// URI.
std::unique_ptr<Source> pathSource(const std::string& path);
// An android.media.MediaDataSource.
std::unique_ptr<Source> callbackSource(JNIEnv* env, jobject dataSource);
// http:// or https:// through java.net.HttpURLConnection on a thread of
// its own (so StrictMode's network check on the caller's thread does not
// apply, as Android's media server does the reads), with the request
// headers given.
std::unique_ptr<Source> httpSource(JNIEnv* env, const std::string& url,
                                   const std::vector<std::pair<std::string, std::string>>& headers);
// pathSource or httpSource by the URI's scheme; null for other schemes.
std::unique_ptr<Source> uriSource(JNIEnv* env, const std::string& uri,
                                  const std::vector<std::pair<std::string, std::string>>& headers);

// Request headers from the arrays of their names and values, as
// setDataSource gets them.
std::vector<std::pair<std::string, std::string>> headerPairs(JNIEnv* env, jobjectArray keys,
                                                             jobjectArray values);

// Runs an extractor operation, serving its reads from `src`.
int32_t extractorRun(uint64_t handle, uint32_t op, int64_t arg, Source* src);

// Video output to a Surface: NV12 frames converted and posted through
// ANativeWindow_lock (a copy; quality debt), or posted as they are into an
// image reader of a YUV or PRIVATE format.
class VideoOut {
public:
    static std::unique_ptr<VideoOut> fromSurface(JNIEnv* env, jobject surface);
    // An ANativeWindow; takes a reference of its own.
    static std::unique_ptr<VideoOut> fromWindow(void* window);
    ~VideoOut();
    // Sets the layout from a codec's output format.
    void setFormat(const Bytes& format);
    // Draws one frame (its time is what an image reader reports); false
    // when the window refused it.
    // An image reader that has every buffer is waited for, `waitNs` at most.
    bool render(const uint8_t* data, size_t len, int64_t timeNs,
                int64_t waitNs = kPictureWaitNs);
    int32_t width() const { return cropW_; }
    int32_t height() const { return cropH_; }

private:
    static constexpr int64_t kPictureWaitNs = 100000000;

    bool postPicture(const uint8_t* data, size_t len, int64_t timeNs, int64_t waitNs);

    void* window_ = nullptr;
    // An image reader for YUV_420_888 gets the pictures as they are (ADR
    // 0278); its producer is connected with the first one.
    bool yuv_ = false;
    andruna_pictures* pictures_ = nullptr;
    bool drawn_ = false;
    andruna_nv12 layout_{};
    int32_t cropX_ = 0, cropY_ = 0, cropW_ = 0, cropH_ = 0;
    int32_t geomW_ = 0, geomH_ = 0;
};

// JavaVM of the process (set by JNI_OnLoad).
JavaVM* vm();
void setVm(JavaVM* vm);
// The JNIEnv of this thread, attaching it when needed (detached on thread
// exit by the caller through ScopedAttach).
class ScopedAttach {
public:
    explicit ScopedAttach(const char* name);
    ~ScopedAttach();
    JNIEnv* env() const { return env_; }

private:
    JNIEnv* env_ = nullptr;
    bool attached_ = false;
};

// The input surface of a MediaCodec.PersistentSurface (media_codec.cpp), or
// null when it was released.
class InputSurface;
std::shared_ptr<InputSurface> persistentInputSurface(JNIEnv* env, jobject surface);

// Registration from JNI_OnLoad.
int registerMediaCodec(JNIEnv* env);
int registerMediaCodecList(JNIEnv* env);
int registerMediaExtractor(JNIEnv* env);
int registerMediaMetadataRetriever(JNIEnv* env);
int registerMediaMuxer(JNIEnv* env);
int registerMediaRecorder(JNIEnv* env);

}  // namespace andruna_media
