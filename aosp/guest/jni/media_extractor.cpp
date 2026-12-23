// Andruna: android.media.MediaExtractor's natives on the host's extractor
// (ADR 0150; aosp/guest/media/andruna_codec.h). The app's source is read
// on the calling thread as the host asks for it (file descriptors and
// paths with pread, MediaDataSource through its readAt, http(s) through
// java.net on a thread of its own); nothing is read ahead beyond the
// host's block. DRM (crypto info, MediaCas) and audio presentations are
// not supported, as on a device without them.

#include <errno.h>
#include <jni.h>
#include <nativehelper/JNIHelp.h>
#include <string.h>

#include <android/log.h>

#include <memory>
#include <mutex>
#include <string>
#include <vector>

#include "media_common.h"
#include "native_held.h"

namespace andruna_media {
namespace {

constexpr const char* kTag = "MediaExtractor-JNI";

jfieldID gContext;
jfieldID gDescriptor;
jmethodID gLimit;
jmethodID gPosition;

struct Extractor {
    ~Extractor() {
        if (h) andruna_extractor_close(h);
    }

    std::mutex mu;
    uint64_t h = 0;
    std::unique_ptr<Source> src;
};

andruna::Held<Extractor> need(JNIEnv* env, jobject thiz) {
    auto x = andruna::heldOf<Extractor>(env, thiz, gContext);
    if (!x) throwIt(env, "java/lang/IllegalStateException", "released");
    return x;
}

void close(Extractor* x) {
    if (x->h) andruna_extractor_close(x->h);
    x->h = 0;
    x->src.reset();
}

// Opens `src` for the extractor; throws IOException as Android does when
// no extractor takes the data.
void open(JNIEnv* env, Extractor* x, std::unique_ptr<Source> src) {
    if (!andruna_codec_available()) {
        throwIt(env, "java/io/IOException", "Failed to instantiate extractor.");
        return;
    }
    if (!src) {
        throwIt(env, "java/io/IOException", "Failed to instantiate extractor.");
        return;
    }
    std::lock_guard<std::mutex> g(x->mu);
    close(x);
    int64_t size = src->size();
    if (size <= 0 || andruna_extractor_create(size, &x->h) != 0) {
        x->h = 0;
        throwIt(env, "java/io/IOException", "Failed to instantiate extractor.");
        return;
    }
    x->src = std::move(src);
    int32_t r = extractorRun(x->h, ANDRUNA_EXTRACTOR_OPEN, 0, x->src.get());
    if (r != 0) {
        __android_log_print(ANDROID_LOG_WARN, kTag, "no extractor for the data (%d)", r);
        close(x);
        throwIt(env, "java/io/IOException", "Failed to instantiate extractor.");
    }
}

void init(JNIEnv*, jclass) {}

void setup(JNIEnv* env, jobject thiz) {
    andruna::setHeld(env, thiz, gContext, std::make_shared<Extractor>());
}

void release(JNIEnv* env, jobject thiz) {
    const auto x = andruna::takeHeld<Extractor>(env, thiz, gContext);
    if (!x) return;
    std::lock_guard<std::mutex> g(x->mu);
    close(x);
}

std::vector<std::pair<std::string, std::string>> headers(JNIEnv* env, jobjectArray keys,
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

void dataSourceUrl(JNIEnv* env, jobject thiz, jobject, jstring path, jobjectArray keys,
                   jobjectArray values) {
    const auto x = need(env, thiz);
    if (!x) return;
    if (!path) {
        throwIt(env, "java/lang/IllegalArgumentException", nullptr);
        return;
    }
    const char* s = env->GetStringUTFChars(path, nullptr);
    std::string uri = s ? s : "";
    env->ReleaseStringUTFChars(path, s);
    open(env, x, uriSource(env, uri, headers(env, keys, values)));
}

void dataSourceFd(JNIEnv* env, jobject thiz, jobject fileDescriptor, jlong offset, jlong length) {
    const auto x = need(env, thiz);
    if (!x) return;
    int fd = fileDescriptor ? env->GetIntField(fileDescriptor, gDescriptor) : -1;
    if (fd < 0) {
        throwIt(env, "java/lang/IllegalArgumentException", nullptr);
        return;
    }
    // MediaExtractor passes 0x7ffffffffffffff for "to the end of the file".
    int64_t len = length >= (int64_t(1) << 50) ? -1 : int64_t(length);
    open(env, x, fdSource(fd, offset, len));
}

void dataSourceCallback(JNIEnv* env, jobject thiz, jobject ds) {
    const auto x = need(env, thiz);
    if (!x) return;
    open(env, x, callbackSource(env, ds));
}

void setMediaCas(JNIEnv* env, jobject, jobject) {
    throwIt(env, "java/lang/IllegalArgumentException", "MediaCas is not supported");
}

// Runs an operation on an open extractor; false (with an exception) on an
// error.
bool run(JNIEnv* env, Extractor* x, uint32_t op, int64_t arg, const char* fail) {
    if (!x->h) {
        throwIt(env, "java/lang/IllegalStateException", "no data source");
        return false;
    }
    int32_t r = extractorRun(x->h, op, arg, x->src.get());
    if (r != 0) {
        throwIt(env, fail, nullptr);
        return false;
    }
    return true;
}

jint trackCount(JNIEnv* env, jobject thiz) {
    const auto x = need(env, thiz);
    if (!x) return 0;
    std::lock_guard<std::mutex> g(x->mu);
    return x->h ? andruna_extractor_track_count(x->h) : 0;
}

jobject formatOf(JNIEnv* env, Extractor* x, int32_t track) {
    int32_t n = andruna_extractor_format(x->h, track, nullptr, 0);
    if (n < 0) {
        throwIt(env, "java/lang/IllegalArgumentException", nullptr);
        return nullptr;
    }
    Bytes f(static_cast<size_t>(n));
    andruna_extractor_format(x->h, track, f.data(), uint32_t(f.size()));
    return formatToMap(env, f);
}

jobject trackFormat(JNIEnv* env, jobject thiz, jint index) {
    const auto x = need(env, thiz);
    if (!x) return nullptr;
    std::lock_guard<std::mutex> g(x->mu);
    if (!x->h || index < 0 || index >= andruna_extractor_track_count(x->h)) {
        throwIt(env, "java/lang/IllegalArgumentException", nullptr);
        return nullptr;
    }
    return formatOf(env, x, index);
}

jobject fileFormat(JNIEnv* env, jobject thiz) {
    const auto x = need(env, thiz);
    if (!x) return nullptr;
    std::lock_guard<std::mutex> g(x->mu);
    if (!x->h) {
        throwIt(env, "java/lang/IllegalStateException", nullptr);
        return nullptr;
    }
    return formatOf(env, x, -1);
}

void select(JNIEnv* env, jobject thiz, jint index) {
    const auto x = need(env, thiz);
    if (!x) return;
    std::lock_guard<std::mutex> g(x->mu);
    run(env, x, ANDRUNA_EXTRACTOR_SELECT, index, "java/lang/IllegalArgumentException");
}

void unselect(JNIEnv* env, jobject thiz, jint index) {
    const auto x = need(env, thiz);
    if (!x) return;
    std::lock_guard<std::mutex> g(x->mu);
    run(env, x, ANDRUNA_EXTRACTOR_UNSELECT, index, "java/lang/IllegalArgumentException");
}

void seekTo(JNIEnv* env, jobject thiz, jlong timeUs, jint) {
    const auto x = need(env, thiz);
    if (!x) return;
    std::lock_guard<std::mutex> g(x->mu);
    // Every mode goes to the sync sample at or before the time (quality
    // debt: SEEK_TO_NEXT_SYNC and SEEK_TO_CLOSEST_SYNC).
    if (x->h) extractorRun(x->h, ANDRUNA_EXTRACTOR_SEEK, timeUs, x->src.get());
}

// The current sample's facts after reading it when needed; false at the
// end or on an error.
bool current(Extractor* x, andruna_media_sample& s) {
    if (!x->h) return false;
    if (extractorRun(x->h, ANDRUNA_EXTRACTOR_PEEK, 0, x->src.get()) != 0) return false;
    s = {};
    s.size = sizeof(s);
    return andruna_extractor_sample(x->h, &s) == 0;
}

jboolean advance(JNIEnv* env, jobject thiz) {
    const auto x = need(env, thiz);
    if (!x) return JNI_FALSE;
    std::lock_guard<std::mutex> g(x->mu);
    if (!x->h) return JNI_FALSE;
    if (extractorRun(x->h, ANDRUNA_EXTRACTOR_ADVANCE, 0, x->src.get()) != 0) return JNI_FALSE;
    andruna_media_sample s{};
    s.size = sizeof(s);
    return andruna_extractor_sample(x->h, &s) == 0 ? JNI_TRUE : JNI_FALSE;
}

jint readSampleData(JNIEnv* env, jobject thiz, jobject buf, jint offset) {
    const auto x = need(env, thiz);
    if (!x) return -1;
    std::lock_guard<std::mutex> g(x->mu);
    andruna_media_sample s{};
    if (!current(x, s)) return -1;
    if (buf == nullptr || offset < 0) {
        throwIt(env, "java/lang/IllegalArgumentException", nullptr);
        return -1;
    }
    jlong cap = env->GetDirectBufferCapacity(buf);
    uint8_t* dst = static_cast<uint8_t*>(env->GetDirectBufferAddress(buf));
    Bytes tmp;
    jbyteArray array = nullptr;
    jint arrayOffset = 0;
    if (dst == nullptr) {
        jclass bb = env->FindClass("java/nio/ByteBuffer");
        jmethodID hasArray = env->GetMethodID(bb, "hasArray", "()Z");
        if (!env->CallBooleanMethod(buf, hasArray)) {
            throwIt(env, "java/lang/IllegalArgumentException", "not a direct or array buffer");
            return -1;
        }
        array = static_cast<jbyteArray>(env->CallObjectMethod(buf, env->GetMethodID(bb, "array", "()[B")));
        arrayOffset = env->CallIntMethod(buf, env->GetMethodID(bb, "arrayOffset", "()I"));
        cap = env->CallIntMethod(buf, env->GetMethodID(bb, "capacity", "()I"));
    }
    if (int64_t(s.bytes) > cap - offset) {
        throwIt(env, "java/lang/IllegalArgumentException", "the sample does not fit");
        return -1;
    }
    if (dst != nullptr) {
        andruna_extractor_sample_data(x->h, dst + offset, uint64_t(cap - offset));
    } else {
        tmp.resize(size_t(s.bytes));
        andruna_extractor_sample_data(x->h, tmp.data(), tmp.size());
        env->SetByteArrayRegion(array, arrayOffset + offset, jsize(tmp.size()),
                                reinterpret_cast<const jbyte*>(tmp.data()));
        env->DeleteLocalRef(array);
    }
    // As Android: the buffer's limit and position frame the sample.
    jobject r = env->CallObjectMethod(buf, gLimit, jint(offset + jint(s.bytes)));
    if (r) env->DeleteLocalRef(r);
    r = env->CallObjectMethod(buf, gPosition, offset);
    if (r) env->DeleteLocalRef(r);
    return jint(s.bytes);
}

jint sampleTrackIndex(JNIEnv* env, jobject thiz) {
    const auto x = need(env, thiz);
    if (!x) return -1;
    std::lock_guard<std::mutex> g(x->mu);
    andruna_media_sample s{};
    return current(x, s) ? s.track : -1;
}

jlong sampleTime(JNIEnv* env, jobject thiz) {
    const auto x = need(env, thiz);
    if (!x) return -1;
    std::lock_guard<std::mutex> g(x->mu);
    andruna_media_sample s{};
    return current(x, s) ? s.time_us : -1;
}

jlong sampleSize(JNIEnv* env, jobject thiz) {
    const auto x = need(env, thiz);
    if (!x) return -1;
    std::lock_guard<std::mutex> g(x->mu);
    andruna_media_sample s{};
    return current(x, s) ? jlong(s.bytes) : -1;
}

jint sampleFlags(JNIEnv* env, jobject thiz) {
    const auto x = need(env, thiz);
    if (!x) return -1;
    std::lock_guard<std::mutex> g(x->mu);
    andruna_media_sample s{};
    return current(x, s) ? s.flags : -1;
}

jboolean cryptoInfo(JNIEnv*, jobject, jobject) { return JNI_FALSE; }
jlong cachedDuration(JNIEnv*, jobject) { return -1; }
jboolean cacheAtEnd(JNIEnv*, jobject) { return JNI_TRUE; }

jobject metrics(JNIEnv* env, jobject) {
    jclass c = env->FindClass("android/os/PersistableBundle");
    return c ? env->NewObject(c, env->GetMethodID(c, "<init>", "()V")) : nullptr;
}

void logSession(JNIEnv*, jobject, jstring) {}

jobject presentations(JNIEnv* env, jobject, jint) {
    jclass c = env->FindClass("java/util/ArrayList");
    return env->NewObject(c, env->GetMethodID(c, "<init>", "()V"));
}

#define M(name, sig, fn) {name, sig, reinterpret_cast<void*>(fn)}
const JNINativeMethod kMethods[] = {
        M("release", "()V", release),
        M("getTrackCount", "()I", trackCount),
        M("getFileFormatNative", "()Ljava/util/Map;", fileFormat),
        M("getTrackFormatNative", "(I)Ljava/util/Map;", trackFormat),
        M("selectTrack", "(I)V", select),
        M("unselectTrack", "(I)V", unselect),
        M("seekTo", "(JI)V", seekTo),
        M("advance", "()Z", advance),
        M("readSampleData", "(Ljava/nio/ByteBuffer;I)I", readSampleData),
        M("getSampleTrackIndex", "()I", sampleTrackIndex),
        M("getSampleTime", "()J", sampleTime),
        M("getSampleSize", "()J", sampleSize),
        M("getSampleFlags", "()I", sampleFlags),
        M("getSampleCryptoInfo", "(Landroid/media/MediaCodec$CryptoInfo;)Z", cryptoInfo),
        M("native_init", "()V", init),
        M("native_setup", "()V", setup),
        M("native_finalize", "()V", release),
        M("nativeSetDataSource",
          "(Landroid/os/IBinder;Ljava/lang/String;[Ljava/lang/String;[Ljava/lang/String;)V",
          dataSourceUrl),
        M("setDataSource", "(Ljava/io/FileDescriptor;JJ)V", dataSourceFd),
        M("setDataSource", "(Landroid/media/MediaDataSource;)V", dataSourceCallback),
        M("nativeSetMediaCas", "(Landroid/os/IHwBinder;)V", setMediaCas),
        M("getCachedDuration", "()J", cachedDuration),
        M("hasCacheReachedEndOfStream", "()Z", cacheAtEnd),
        M("native_getMetrics", "()Landroid/os/PersistableBundle;", metrics),
        M("native_setLogSessionId", "(Ljava/lang/String;)V", logSession),
        M("native_getAudioPresentations", "(I)Ljava/util/List;", presentations),
};
#undef M

}  // namespace

int registerMediaExtractor(JNIEnv* env) {
    jclass cls = env->FindClass("android/media/MediaExtractor");
    jclass fd = env->FindClass("java/io/FileDescriptor");
    jclass bb = env->FindClass("java/nio/ByteBuffer");
    if (!cls || !fd || !bb) {
        env->ExceptionClear();
        return -1;
    }
    for (const JNINativeMethod& m : kMethods) {
        if (env->RegisterNatives(cls, &m, 1) < 0) {
            env->ExceptionClear();
            __android_log_print(ANDROID_LOG_WARN, kTag, "%s%s not registered", m.name, m.signature);
        }
    }
    gContext = env->GetFieldID(cls, "mNativeContext", "J");
    gDescriptor = env->GetFieldID(fd, "descriptor", "I");
    gLimit = env->GetMethodID(bb, "limit", "(I)Ljava/nio/Buffer;");
    gPosition = env->GetMethodID(bb, "position", "(I)Ljava/nio/Buffer;");
    if (!gContext || !gDescriptor || !gLimit || !gPosition) {
        env->ExceptionClear();
        return -1;
    }
    return 0;
}

}  // namespace andruna_media
