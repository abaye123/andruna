// Andruna: shared pieces of libmedia_jni.so's natives (ADR 0150); see
// media_common.h.

#include "media_common.h"

#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#include <android/log.h>

#include <algorithm>
#include <condition_variable>
#include <mutex>
#include <thread>

#include "pictures.h"

namespace andruna_media {

namespace {

constexpr const char* kTag = "AndrunaMedia";
JavaVM* gVm = nullptr;

bool cleared(JNIEnv* env) {
    if (env->ExceptionCheck()) {
        env->ExceptionClear();
        return true;
    }
    return false;
}

void put(Bytes& out, uint8_t type, const char* key, const void* v, uint32_t len) {
    uint16_t kl = uint16_t(strlen(key));
    out.push_back(type);
    out.push_back(uint8_t(kl));
    out.push_back(uint8_t(kl >> 8));
    out.insert(out.end(), key, key + kl);
    for (int i = 0; i < 4; ++i) out.push_back(uint8_t(len >> (8 * i)));
    const uint8_t* b = static_cast<const uint8_t*>(v);
    out.insert(out.end(), b, b + len);
}

template <typename T>
T le(const Bytes& b) {
    T v{};
    memcpy(&v, b.data(), std::min(sizeof(T), b.size()));
    return v;
}

}  // namespace

JavaVM* vm() { return gVm; }
void setVm(JavaVM* v) { gVm = v; }

ScopedAttach::ScopedAttach(const char* name) {
    if (gVm->GetEnv(reinterpret_cast<void**>(&env_), JNI_VERSION_1_6) == JNI_OK) return;
    JavaVMAttachArgs a{JNI_VERSION_1_6, name, nullptr};
    if (gVm->AttachCurrentThread(&env_, &a) == JNI_OK) {
        attached_ = true;
    } else {
        env_ = nullptr;
    }
}

ScopedAttach::~ScopedAttach() {
    if (attached_) gVm->DetachCurrentThread();
}

void throwIt(JNIEnv* env, const char* cls, const char* msg) {
    if (env->ExceptionCheck()) return;
    jclass c = env->FindClass(cls);
    if (c == nullptr) {
        env->ExceptionClear();
        c = env->FindClass("java/lang/RuntimeException");
    }
    if (c != nullptr) env->ThrowNew(c, msg);
}

std::vector<Entry> parseFormat(const uint8_t* d, size_t len) {
    std::vector<Entry> out;
    size_t p = 0;
    while (p + 3 <= len) {
        uint8_t t = d[p];
        size_t kl = size_t(d[p + 1]) | (size_t(d[p + 2]) << 8);
        p += 3;
        if (p + kl + 4 > len) break;
        std::string key(reinterpret_cast<const char*>(d + p), kl);
        p += kl;
        size_t vl = size_t(d[p]) | (size_t(d[p + 1]) << 8) | (size_t(d[p + 2]) << 16) |
                    (size_t(d[p + 3]) << 24);
        p += 4;
        if (p + vl > len) break;
        out.push_back(Entry{t, key, Bytes(d + p, d + p + vl)});
        p += vl;
    }
    return out;
}

void putInt(Bytes& out, const char* key, int32_t v) { put(out, ANDRUNA_FORMAT_INT, key, &v, 4); }
void putLong(Bytes& out, const char* key, int64_t v) { put(out, ANDRUNA_FORMAT_LONG, key, &v, 8); }
void putFloat(Bytes& out, const char* key, float v) { put(out, ANDRUNA_FORMAT_FLOAT, key, &v, 4); }
void putString(Bytes& out, const char* key, const std::string& v) {
    put(out, ANDRUNA_FORMAT_STRING, key, v.data(), uint32_t(v.size()));
}
void putBytes(Bytes& out, const char* key, const uint8_t* v, size_t len) {
    put(out, ANDRUNA_FORMAT_BYTES, key, v, uint32_t(len));
}

int64_t formatInt(const Bytes& format, const char* key, int64_t fallback) {
    for (const Entry& e : parseFormat(format.data(), format.size())) {
        if (e.key != key) continue;
        switch (e.type) {
            case ANDRUNA_FORMAT_INT: return le<int32_t>(e.value);
            case ANDRUNA_FORMAT_LONG: return le<int64_t>(e.value);
            case ANDRUNA_FORMAT_FLOAT: return int64_t(le<float>(e.value));
            default: return fallback;
        }
    }
    return fallback;
}

std::string formatString(const Bytes& format, const char* key) {
    for (const Entry& e : parseFormat(format.data(), format.size())) {
        if (e.key == key && e.type == ANDRUNA_FORMAT_STRING) {
            return std::string(e.value.begin(), e.value.end());
        }
    }
    return {};
}

jobject directBuffer(JNIEnv* env, void* data, int64_t capacity) {
    jobject b = env->NewDirectByteBuffer(data, capacity);
    if (b == nullptr) {
        cleared(env);
        return nullptr;
    }
    static jclass orderCls = static_cast<jclass>(env->NewGlobalRef(env->FindClass("java/nio/ByteOrder")));
    static jmethodID native = env->GetStaticMethodID(orderCls, "nativeOrder", "()Ljava/nio/ByteOrder;");
    static jclass bbCls = static_cast<jclass>(env->NewGlobalRef(env->FindClass("java/nio/ByteBuffer")));
    static jmethodID order = env->GetMethodID(bbCls, "order", "(Ljava/nio/ByteOrder;)Ljava/nio/ByteBuffer;");
    jobject o = env->CallStaticObjectMethod(orderCls, native);
    if (o != nullptr) {
        jobject r = env->CallObjectMethod(b, order, o);
        if (r != nullptr) env->DeleteLocalRef(r);
        env->DeleteLocalRef(o);
    }
    cleared(env);
    return b;
}

jobject formatToMap(JNIEnv* env, const Bytes& format) {
    jclass mapCls = env->FindClass("java/util/HashMap");
    jmethodID ctor = env->GetMethodID(mapCls, "<init>", "()V");
    jmethodID putM = env->GetMethodID(mapCls, "put",
                                      "(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;");
    jobject map = env->NewObject(mapCls, ctor);
    if (map == nullptr) return nullptr;
    jclass intCls = env->FindClass("java/lang/Integer");
    jmethodID intOf = env->GetStaticMethodID(intCls, "valueOf", "(I)Ljava/lang/Integer;");
    jclass longCls = env->FindClass("java/lang/Long");
    jmethodID longOf = env->GetStaticMethodID(longCls, "valueOf", "(J)Ljava/lang/Long;");
    jclass floatCls = env->FindClass("java/lang/Float");
    jmethodID floatOf = env->GetStaticMethodID(floatCls, "valueOf", "(F)Ljava/lang/Float;");
    jclass bbCls = env->FindClass("java/nio/ByteBuffer");
    jmethodID allocate = env->GetStaticMethodID(bbCls, "allocateDirect", "(I)Ljava/nio/ByteBuffer;");
    for (const Entry& e : parseFormat(format.data(), format.size())) {
        jobject v = nullptr;
        switch (e.type) {
            case ANDRUNA_FORMAT_INT:
                v = env->CallStaticObjectMethod(intCls, intOf, le<int32_t>(e.value));
                break;
            case ANDRUNA_FORMAT_LONG:
                v = env->CallStaticObjectMethod(longCls, longOf, le<int64_t>(e.value));
                break;
            case ANDRUNA_FORMAT_FLOAT:
                v = env->CallStaticObjectMethod(floatCls, floatOf, le<float>(e.value));
                break;
            case ANDRUNA_FORMAT_STRING:
                v = env->NewStringUTF(std::string(e.value.begin(), e.value.end()).c_str());
                break;
            case ANDRUNA_FORMAT_BYTES: {
                v = env->CallStaticObjectMethod(bbCls, allocate, jint(e.value.size()));
                void* p = v ? env->GetDirectBufferAddress(v) : nullptr;
                if (p && !e.value.empty()) memcpy(p, e.value.data(), e.value.size());
                break;
            }
            default: break;
        }
        if (cleared(env) || v == nullptr) continue;
        jstring k = env->NewStringUTF(e.key.c_str());
        jobject old = env->CallObjectMethod(map, putM, k, v);
        if (old) env->DeleteLocalRef(old);
        env->DeleteLocalRef(k);
        env->DeleteLocalRef(v);
        cleared(env);
    }
    return map;
}

bool arraysToFormat(JNIEnv* env, jobjectArray keys, jobjectArray values, Bytes& out) {
    if (keys == nullptr || values == nullptr) return true;
    jsize n = env->GetArrayLength(keys);
    if (env->GetArrayLength(values) != n) return false;
    jclass strCls = env->FindClass("java/lang/String");
    jclass intCls = env->FindClass("java/lang/Integer");
    jclass longCls = env->FindClass("java/lang/Long");
    jclass floatCls = env->FindClass("java/lang/Float");
    jclass bbCls = env->FindClass("java/nio/ByteBuffer");
    jmethodID intValue = env->GetMethodID(intCls, "intValue", "()I");
    jmethodID longValue = env->GetMethodID(longCls, "longValue", "()J");
    jmethodID floatValue = env->GetMethodID(floatCls, "floatValue", "()F");
    jmethodID position = env->GetMethodID(bbCls, "position", "()I");
    jmethodID limit = env->GetMethodID(bbCls, "limit", "()I");
    jmethodID hasArray = env->GetMethodID(bbCls, "hasArray", "()Z");
    jmethodID array = env->GetMethodID(bbCls, "array", "()[B");
    jmethodID arrayOffset = env->GetMethodID(bbCls, "arrayOffset", "()I");
    jmethodID getBytes = env->GetMethodID(bbCls, "get", "(I)B");
    for (jsize i = 0; i < n; ++i) {
        jstring k = static_cast<jstring>(env->GetObjectArrayElement(keys, i));
        jobject v = env->GetObjectArrayElement(values, i);
        if (k == nullptr) continue;
        const char* ks = env->GetStringUTFChars(k, nullptr);
        std::string key = ks ? ks : "";
        if (ks) env->ReleaseStringUTFChars(k, ks);
        if (v == nullptr) {
            // A null value removes nothing here: the key is left out.
        } else if (env->IsInstanceOf(v, intCls)) {
            putInt(out, key.c_str(), env->CallIntMethod(v, intValue));
        } else if (env->IsInstanceOf(v, longCls)) {
            putLong(out, key.c_str(), env->CallLongMethod(v, longValue));
        } else if (env->IsInstanceOf(v, floatCls)) {
            float f = env->CallFloatMethod(v, floatValue);
            put(out, ANDRUNA_FORMAT_FLOAT, key.c_str(), &f, 4);
        } else if (env->IsInstanceOf(v, strCls)) {
            const char* s = env->GetStringUTFChars(static_cast<jstring>(v), nullptr);
            putString(out, key.c_str(), s ? s : "");
            if (s) env->ReleaseStringUTFChars(static_cast<jstring>(v), s);
        } else if (env->IsInstanceOf(v, bbCls)) {
            jint pos = env->CallIntMethod(v, position);
            jint lim = env->CallIntMethod(v, limit);
            Bytes b(size_t(std::max(0, lim - pos)));
            uint8_t* p = static_cast<uint8_t*>(env->GetDirectBufferAddress(v));
            if (p != nullptr) {
                memcpy(b.data(), p + pos, b.size());
            } else if (env->CallBooleanMethod(v, hasArray)) {
                jbyteArray a = static_cast<jbyteArray>(env->CallObjectMethod(v, array));
                jint off = env->CallIntMethod(v, arrayOffset);
                env->GetByteArrayRegion(a, off + pos, jsize(b.size()), reinterpret_cast<jbyte*>(b.data()));
                env->DeleteLocalRef(a);
            } else {
                for (jint j = pos; j < lim; ++j) b[size_t(j - pos)] = uint8_t(env->CallByteMethod(v, getBytes, j));
            }
            put(out, ANDRUNA_FORMAT_BYTES, key.c_str(), b.data(), uint32_t(b.size()));
        }
        cleared(env);
        env->DeleteLocalRef(k);
        if (v) env->DeleteLocalRef(v);
    }
    return true;
}

// ---------------------------------------------------------------------
// Sources

namespace {

class FdSource : public Source {
public:
    FdSource(int fd, int64_t offset, int64_t length) : fd_(fd), offset_(offset), length_(length) {}
    ~FdSource() override {
        if (fd_ >= 0) close(fd_);
    }
    int64_t size() override {
        if (length_ >= 0) return length_;
        struct stat st;
        if (fstat(fd_, &st) != 0) return -errno;
        return std::max<int64_t>(0, int64_t(st.st_size) - offset_);
    }
    int64_t readAt(uint64_t off, void* buf, size_t len) override {
        int64_t total = size();
        if (total < 0) return total;
        if (int64_t(off) >= total) return 0;
        len = size_t(std::min<int64_t>(int64_t(len), total - int64_t(off)));
        size_t done = 0;
        while (done < len) {
            ssize_t n = pread(fd_, static_cast<uint8_t*>(buf) + done, len - done,
                              off_t(offset_ + int64_t(off) + int64_t(done)));
            if (n < 0 && errno == EINTR) continue;
            if (n < 0) return -errno;
            if (n == 0) break;
            done += size_t(n);
        }
        return int64_t(done);
    }

private:
    int fd_;
    int64_t offset_;
    int64_t length_;
};

class CallbackSource : public Source {
public:
    CallbackSource(JNIEnv* env, jobject ds) {
        ds_ = env->NewGlobalRef(ds);
        jclass c = env->GetObjectClass(ds);
        getSize_ = env->GetMethodID(c, "getSize", "()J");
        readAt_ = env->GetMethodID(c, "readAt", "(J[BII)I");
        cleared(env);
    }
    ~CallbackSource() override {
        JNIEnv* env = nullptr;
        if (gVm->GetEnv(reinterpret_cast<void**>(&env), JNI_VERSION_1_6) == JNI_OK) {
            if (buf_) env->DeleteGlobalRef(buf_);
            env->DeleteGlobalRef(ds_);
        }
    }
    int64_t size() override {
        JNIEnv* env = current();
        if (!env || !getSize_) return -EIO;
        jlong n = env->CallLongMethod(ds_, getSize_);
        if (cleared(env)) return -EIO;
        // Unknown sizes (-1) are not supported by the extractor.
        return n < 0 ? -EOPNOTSUPP : n;
    }
    int64_t readAt(uint64_t off, void* buf, size_t len) override {
        JNIEnv* env = current();
        if (!env || !readAt_) return -EIO;
        size_t done = 0;
        while (done < len) {
            jint chunk = jint(std::min<size_t>(len - done, 64 * 1024));
            if (!buf_) {
                jbyteArray a = env->NewByteArray(64 * 1024);
                if (!a) return -ENOMEM;
                buf_ = static_cast<jbyteArray>(env->NewGlobalRef(a));
                env->DeleteLocalRef(a);
            }
            jint n = env->CallIntMethod(ds_, readAt_, jlong(off + done), buf_, 0, chunk);
            if (cleared(env)) return -EIO;
            if (n <= 0) break;
            env->GetByteArrayRegion(buf_, 0, n, reinterpret_cast<jbyte*>(buf) + done);
            done += size_t(n);
        }
        return int64_t(done);
    }

private:
    static JNIEnv* current() {
        JNIEnv* env = nullptr;
        return gVm->GetEnv(reinterpret_cast<void**>(&env), JNI_VERSION_1_6) == JNI_OK ? env : nullptr;
    }
    jobject ds_ = nullptr;
    jbyteArray buf_ = nullptr;
    jmethodID getSize_ = nullptr;
    jmethodID readAt_ = nullptr;
};

// HTTP through java.net on a thread of its own. Reads are sequential on
// one connection; a read elsewhere opens a new one with a Range header.
class HttpSource : public Source {
public:
    HttpSource(std::string url, std::vector<std::pair<std::string, std::string>> headers)
        : url_(std::move(url)), headers_(std::move(headers)) {
        thread_ = std::thread([this] { main(); });
    }
    ~HttpSource() override {
        {
            std::lock_guard<std::mutex> g(mu_);
            quit_ = true;
            cv_.notify_all();
        }
        thread_.join();
    }
    int64_t size() override {
        std::unique_lock<std::mutex> g(mu_);
        cv_.wait(g, [this] { return ready_; });
        return total_;
    }
    int64_t readAt(uint64_t off, void* buf, size_t len) override {
        std::unique_lock<std::mutex> g(mu_);
        cv_.wait(g, [this] { return ready_; });
        if (total_ < 0) return total_;
        reqOff_ = off;
        reqBuf_ = static_cast<uint8_t*>(buf);
        reqLen_ = len;
        reqDone_ = false;
        pending_ = true;
        cv_.notify_all();
        cv_.wait(g, [this] { return reqDone_; });
        return reqResult_;
    }

private:
    void main() {
        ScopedAttach attach("MediaHTTP");
        JNIEnv* env = attach.env();
        int64_t total = env ? open(env, 0) : -EIO;
        {
            std::lock_guard<std::mutex> g(mu_);
            total_ = total;
            ready_ = true;
            cv_.notify_all();
        }
        while (true) {
            std::unique_lock<std::mutex> g(mu_);
            cv_.wait(g, [this] { return quit_ || pending_; });
            if (quit_) break;
            uint64_t off = reqOff_;
            uint8_t* buf = reqBuf_;
            size_t len = reqLen_;
            pending_ = false;
            g.unlock();
            int64_t r = read(env, off, buf, len);
            g.lock();
            reqResult_ = r;
            reqDone_ = true;
            cv_.notify_all();
        }
        if (env) closeConnection(env);
    }

    void closeConnection(JNIEnv* env) {
        if (in_) {
            jclass c = env->GetObjectClass(in_);
            env->CallVoidMethod(in_, env->GetMethodID(c, "close", "()V"));
            cleared(env);
            env->DeleteGlobalRef(in_);
            in_ = nullptr;
        }
        if (conn_) {
            jclass c = env->GetObjectClass(conn_);
            env->CallVoidMethod(conn_, env->GetMethodID(c, "disconnect", "()V"));
            cleared(env);
            env->DeleteGlobalRef(conn_);
            conn_ = nullptr;
        }
    }

    // Opens a connection reading from `off`; returns the source's length
    // or a negative errno.
    int64_t open(JNIEnv* env, uint64_t off) {
        closeConnection(env);
        jclass urlCls = env->FindClass("java/net/URL");
        jmethodID urlCtor = env->GetMethodID(urlCls, "<init>", "(Ljava/lang/String;)V");
        jstring s = env->NewStringUTF(url_.c_str());
        jobject url = env->NewObject(urlCls, urlCtor, s);
        env->DeleteLocalRef(s);
        if (cleared(env) || !url) return -EINVAL;
        jobject conn = env->CallObjectMethod(url, env->GetMethodID(urlCls, "openConnection", "()Ljava/net/URLConnection;"));
        env->DeleteLocalRef(url);
        if (cleared(env) || !conn) return -EIO;
        jclass hc = env->FindClass("java/net/HttpURLConnection");
        jmethodID setProp = env->GetMethodID(hc, "setRequestProperty", "(Ljava/lang/String;Ljava/lang/String;)V");
        auto prop = [&](const std::string& k, const std::string& v) {
            jstring a = env->NewStringUTF(k.c_str());
            jstring b = env->NewStringUTF(v.c_str());
            env->CallVoidMethod(conn, setProp, a, b);
            env->DeleteLocalRef(a);
            env->DeleteLocalRef(b);
            cleared(env);
        };
        for (const auto& h : headers_) prop(h.first, h.second);
        prop("Range", "bytes=" + std::to_string(off) + "-");
        env->CallVoidMethod(conn, env->GetMethodID(hc, "setConnectTimeout", "(I)V"), 30000);
        env->CallVoidMethod(conn, env->GetMethodID(hc, "setReadTimeout", "(I)V"), 30000);
        cleared(env);
        jint code = env->CallIntMethod(conn, env->GetMethodID(hc, "getResponseCode", "()I"));
        if (cleared(env) || (code != 200 && code != 206)) {
            __android_log_print(ANDROID_LOG_WARN, kTag, "HTTP %d for a media source", code);
            env->DeleteLocalRef(conn);
            return -EIO;
        }
        int64_t total = -1;
        if (code == 206) {
            jstring k = env->NewStringUTF("Content-Range");
            jstring v = static_cast<jstring>(env->CallObjectMethod(
                    conn, env->GetMethodID(hc, "getHeaderField", "(Ljava/lang/String;)Ljava/lang/String;"), k));
            env->DeleteLocalRef(k);
            if (v && !cleared(env)) {
                const char* c = env->GetStringUTFChars(v, nullptr);
                const char* slash = c ? strrchr(c, '/') : nullptr;
                if (slash && slash[1] != '*') total = strtoll(slash + 1, nullptr, 10);
                if (c) env->ReleaseStringUTFChars(v, c);
                env->DeleteLocalRef(v);
            }
        } else {
            jlong n = env->CallLongMethod(conn, env->GetMethodID(hc, "getContentLengthLong", "()J"));
            if (!cleared(env) && n >= 0) total = n;
        }
        jobject in = env->CallObjectMethod(conn, env->GetMethodID(hc, "getInputStream", "()Ljava/io/InputStream;"));
        if (cleared(env) || !in) {
            env->DeleteLocalRef(conn);
            return -EIO;
        }
        conn_ = env->NewGlobalRef(conn);
        in_ = env->NewGlobalRef(in);
        env->DeleteLocalRef(conn);
        env->DeleteLocalRef(in);
        pos_ = code == 206 ? off : 0;
        if (total < 0) return total_ > 0 ? total_ : -EOPNOTSUPP;  // no length: unsupported
        return total;
    }

    int64_t read(JNIEnv* env, uint64_t off, uint8_t* buf, size_t len) {
        if (!env) return -EIO;
        if (!in_ || off < pos_ || off > pos_ + 256 * 1024) {
            int64_t r = open(env, off);
            if (r < 0) return r;
        }
        jclass isCls = env->FindClass("java/io/InputStream");
        jmethodID readM = env->GetMethodID(isCls, "read", "([BII)I");
        if (!array_) {
            jbyteArray a = env->NewByteArray(64 * 1024);
            array_ = static_cast<jbyteArray>(env->NewGlobalRef(a));
            env->DeleteLocalRef(a);
        }
        // Skip to the offset (a server that ignored the range, or a short
        // jump forward).
        while (pos_ < off) {
            jint n = env->CallIntMethod(in_, readM, array_, 0, jint(std::min<uint64_t>(off - pos_, 64 * 1024)));
            if (cleared(env) || n <= 0) return -EIO;
            pos_ += uint64_t(n);
        }
        size_t done = 0;
        while (done < len) {
            jint n = env->CallIntMethod(in_, readM, array_, 0, jint(std::min<size_t>(len - done, 64 * 1024)));
            if (cleared(env)) return done > 0 ? int64_t(done) : -EIO;
            if (n <= 0) break;
            env->GetByteArrayRegion(array_, 0, n, reinterpret_cast<jbyte*>(buf + done));
            done += size_t(n);
            pos_ += uint64_t(n);
        }
        return int64_t(done);
    }

    std::string url_;
    std::vector<std::pair<std::string, std::string>> headers_;
    std::thread thread_;
    std::mutex mu_;
    std::condition_variable cv_;
    bool quit_ = false, ready_ = false, pending_ = false, reqDone_ = false;
    int64_t total_ = -EIO;
    uint64_t reqOff_ = 0;
    uint8_t* reqBuf_ = nullptr;
    size_t reqLen_ = 0;
    int64_t reqResult_ = 0;
    // Thread-owned.
    jobject conn_ = nullptr;
    jobject in_ = nullptr;
    jbyteArray array_ = nullptr;
    uint64_t pos_ = 0;
};

}  // namespace

std::unique_ptr<Source> fdSource(int fd, int64_t offset, int64_t length) {
    int d = fcntl(fd, F_DUPFD_CLOEXEC, 0);
    if (d < 0) return nullptr;
    return std::make_unique<FdSource>(d, offset, length);
}

std::unique_ptr<Source> pathSource(const std::string& path) {
    std::string p = path.rfind("file://", 0) == 0 ? path.substr(7) : path;
    if (p.empty() || p[0] != '/') return nullptr;
    int fd = open(p.c_str(), O_RDONLY | O_CLOEXEC);
    if (fd < 0) return nullptr;
    return std::make_unique<FdSource>(fd, 0, -1);
}

std::unique_ptr<Source> callbackSource(JNIEnv* env, jobject ds) {
    if (ds == nullptr) return nullptr;
    return std::make_unique<CallbackSource>(env, ds);
}

std::unique_ptr<Source> httpSource(JNIEnv*, const std::string& url,
                                   const std::vector<std::pair<std::string, std::string>>& headers) {
    return std::make_unique<HttpSource>(url, headers);
}

std::unique_ptr<Source> uriSource(JNIEnv* env, const std::string& uri,
                                  const std::vector<std::pair<std::string, std::string>>& headers) {
    if (uri.rfind("http://", 0) == 0 || uri.rfind("https://", 0) == 0) {
        return httpSource(env, uri, headers);
    }
    return pathSource(uri);
}

std::vector<std::pair<std::string, std::string>> headerPairs(JNIEnv* env, jobjectArray keys,
                                                             jobjectArray values) {
    std::vector<std::pair<std::string, std::string>> out;
    if (!keys || !values) return out;
    jsize n = std::min(env->GetArrayLength(keys), env->GetArrayLength(values));
    for (jsize i = 0; i < n; ++i) {
        auto str = [&](jobjectArray a) {
            jstring s = static_cast<jstring>(env->GetObjectArrayElement(a, i));
            std::string r;
            if (s) {
                const char* c = env->GetStringUTFChars(s, nullptr);
                if (c) r = c;
                env->ReleaseStringUTFChars(s, c);
                env->DeleteLocalRef(s);
            }
            return r;
        };
        out.emplace_back(str(keys), str(values));
    }
    return out;
}

int32_t extractorRun(uint64_t h, uint32_t op, int64_t arg, Source* src) {
    andruna_media_io io{};
    io.size = sizeof(io);
    int32_t r = andruna_extractor_call(h, op, arg, &io);
    std::vector<uint8_t> buf;
    while (r == ANDRUNA_MEDIA_READ) {
        buf.resize(io.length);
        int64_t n = src ? src->readAt(io.offset, buf.data(), buf.size()) : -EIO;
        r = andruna_extractor_supply(h, buf.data(), n, &io);
    }
    return r;
}

// ---------------------------------------------------------------------
// Video output

namespace {

constexpr int32_t kRgba8888 = 1;  // AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM
constexpr int32_t kRgbx8888 = 2;

struct WindowBuffer {  // ANativeWindow_Buffer
    int32_t width;
    int32_t height;
    int32_t stride;
    int32_t format;
    void* bits;
    uint32_t reserved[6];
};

struct WindowApi {
    void* (*fromSurface)(JNIEnv*, jobject) = nullptr;
    void (*acquire)(void*) = nullptr;
    void (*release)(void*) = nullptr;
    int32_t (*lock)(void*, WindowBuffer*, void*) = nullptr;
    int32_t (*unlockAndPost)(void*) = nullptr;
    int32_t (*setGeometry)(void*, int32_t, int32_t, int32_t) = nullptr;
    bool ok = false;
};

const WindowApi& windowApi() {
    static WindowApi api = [] {
        WindowApi a;
        void* lib = dlopen("libandroid.so", RTLD_NOW);
        if (lib == nullptr) return a;
        a.fromSurface = reinterpret_cast<void* (*)(JNIEnv*, jobject)>(dlsym(lib, "ANativeWindow_fromSurface"));
        a.acquire = reinterpret_cast<void (*)(void*)>(dlsym(lib, "ANativeWindow_acquire"));
        a.release = reinterpret_cast<void (*)(void*)>(dlsym(lib, "ANativeWindow_release"));
        a.lock = reinterpret_cast<int32_t (*)(void*, WindowBuffer*, void*)>(dlsym(lib, "ANativeWindow_lock"));
        a.unlockAndPost = reinterpret_cast<int32_t (*)(void*)>(dlsym(lib, "ANativeWindow_unlockAndPost"));
        a.setGeometry = reinterpret_cast<int32_t (*)(void*, int32_t, int32_t, int32_t)>(
                dlsym(lib, "ANativeWindow_setBuffersGeometry"));
        a.ok = a.fromSurface && a.acquire && a.release && a.lock && a.unlockAndPost;
        return a;
    }();
    return api;
}

constexpr int32_t kYcbcr420 = 0x23;  // HAL_PIXEL_FORMAT_YCbCr_420_888
constexpr int32_t kApiMedia = 3;     // NATIVE_WINDOW_API_MEDIA
// How long a picture waits for the reader to give a buffer back.
constexpr int64_t kPictureWaitNs = 100000000;

bool takesYuv(void* window) {
    const andruna_picture_functions* p = pictureFunctions();
    return p != nullptr && p->format(static_cast<ANativeWindow*>(window)) == kYcbcr420;
}

}  // namespace

std::unique_ptr<VideoOut> VideoOut::fromSurface(JNIEnv* env, jobject surface) {
    if (surface == nullptr) return nullptr;
    const WindowApi& api = windowApi();
    if (!api.ok) {
        __android_log_print(ANDROID_LOG_WARN, kTag, "no ANativeWindow functions: video is not shown");
        return nullptr;
    }
    void* w = api.fromSurface(env, surface);
    cleared(env);
    if (w == nullptr) return nullptr;
    auto v = std::unique_ptr<VideoOut>(new VideoOut());
    v->window_ = w;
    v->yuv_ = takesYuv(w);
    return v;
}

std::unique_ptr<VideoOut> VideoOut::fromWindow(void* window) {
    const WindowApi& api = windowApi();
    if (window == nullptr || !api.ok) return nullptr;
    api.acquire(window);
    auto v = std::unique_ptr<VideoOut>(new VideoOut());
    v->window_ = window;
    v->yuv_ = takesYuv(window);
    return v;
}

VideoOut::~VideoOut() {
    if (window_ == nullptr) return;
    if (const andruna_picture_functions* p = pictureFunctions()) {
        p->disconnect(pictures_);
        if (drawn_) p->drawing_done(static_cast<ANativeWindow*>(window_));
    }
    windowApi().release(window_);
}

void VideoOut::setFormat(const Bytes& f) {
    layout_.size = sizeof(layout_);
    layout_.width = uint32_t(formatInt(f, "width", 0));
    layout_.height = uint32_t(formatInt(f, "height", 0));
    layout_.stride = uint32_t(formatInt(f, "stride", layout_.width));
    layout_.slice_height = uint32_t(formatInt(f, "slice-height", layout_.height));
    layout_.flags = 0;
    // 1: BT.709; 6: BT.2020, whose matrix is nearer to it than to BT.601.
    int32_t standard = formatInt(f, "color-standard", 4);
    if (standard == 1 || standard == 6) layout_.flags |= ANDRUNA_NV12_BT709;
    if (formatInt(f, "color-range", 2) == 1) layout_.flags |= ANDRUNA_NV12_FULL_RANGE;
    cropX_ = int32_t(formatInt(f, "crop-left", 0));
    cropY_ = int32_t(formatInt(f, "crop-top", 0));
    cropW_ = int32_t(formatInt(f, "crop-right", layout_.width - 1)) - cropX_ + 1;
    cropH_ = int32_t(formatInt(f, "crop-bottom", layout_.height - 1)) - cropY_ + 1;
    // The window's buffers take the picture's size, as a decoder's output
    // does on Android (the consumer scales them).
    const WindowApi& api = windowApi();
    if (window_ && !yuv_ && api.setGeometry && cropW_ > 0 && cropH_ > 0) {
        api.setGeometry(window_, cropW_, cropH_, kRgba8888);
    }
}

// Queues the picture into an image reader for YUV_420_888. NV12 has one
// chroma sample for two pixels each way.
bool VideoOut::postPicture(const uint8_t* data, size_t len, int64_t timeNs) {
    const andruna_picture_functions* p = pictureFunctions();
    const size_t stride = layout_.stride, x = size_t(cropX_ & ~1), y = size_t(cropY_ & ~1);
    const size_t w = size_t(cropW_ & ~1), h = size_t(cropH_ & ~1);
    if (w == 0 || h == 0 || x + w > stride || y + h > layout_.slice_height ||
        len < stride * (layout_.slice_height + (y + h) / 2 - 1) + x + w) {
        return false;
    }
    if (pictures_ == nullptr) {
        pictures_ = p->connect(static_cast<ANativeWindow*>(window_), kApiMedia);
        if (pictures_ == nullptr) return false;
    }
    andruna_nv12_picture picture{};
    picture.y = data + stride * y + x;
    picture.cbcr = data + stride * (layout_.slice_height + y / 2) + x;
    picture.stride = int32_t(stride);
    picture.width = int32_t(w);
    picture.height = int32_t(h);
    return p->post_nv12(pictures_, &picture, timeNs, kPictureWaitNs) == 0;
}

bool VideoOut::render(const uint8_t* data, size_t len, int64_t timeNs) {
    if (!window_ || cropW_ <= 0 || cropH_ <= 0 || !andruna_media_nv12_to_rgba) return false;
    if (yuv_) return postPicture(data, len, timeNs);
    const WindowApi& api = windowApi();
    drawn_ = true;
    if (const andruna_picture_functions* p = pictureFunctions()) {
        p->drawing_time(static_cast<ANativeWindow*>(window_), timeNs);
    }
    WindowBuffer b{};
    if (api.lock(window_, &b, nullptr) != 0 || b.bits == nullptr) return false;
    if (b.format != kRgba8888 && b.format != kRgbx8888) {
        // Only 32-bit RGB buffers are written; others are posted unchanged.
        api.unlockAndPost(window_);
        return false;
    }
    bool ok;
    if (b.width == cropW_ && b.height == cropH_) {
        ok = andruna_media_nv12_to_rgba(data, len, &layout_, uint32_t(cropX_), uint32_t(cropY_),
                                        uint32_t(cropW_), uint32_t(cropH_), b.bits,
                                        uint32_t(b.stride)) == 0;
    } else {
        // Scaled to the window (VIDEO_SCALING_MODE_SCALE_TO_FIT), nearest
        // pixel.
        std::vector<uint32_t> frame(size_t(cropW_) * size_t(cropH_));
        ok = andruna_media_nv12_to_rgba(data, len, &layout_, uint32_t(cropX_), uint32_t(cropY_),
                                        uint32_t(cropW_), uint32_t(cropH_), frame.data(),
                                        uint32_t(cropW_)) == 0;
        if (ok) {
            uint32_t* dst = static_cast<uint32_t*>(b.bits);
            for (int32_t y = 0; y < b.height; ++y) {
                const uint32_t* src = frame.data() + size_t(y * cropH_ / b.height) * size_t(cropW_);
                uint32_t* row = dst + size_t(y) * size_t(b.stride);
                for (int32_t x = 0; x < b.width; ++x) row[x] = src[x * cropW_ / b.width];
            }
        }
    }
    api.unlockAndPost(window_);
    return ok;
}

}  // namespace andruna_media
