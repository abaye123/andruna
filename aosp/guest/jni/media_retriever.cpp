// Andruna: android.media.MediaMetadataRetriever's natives (ADR 0269). The
// host reads what the file says of itself and decodes the pictures
// (crates/andruna-media/src/retriever.rs, through the extractor of
// aosp/guest/media/andruna_codec.h); here the app's source is read for it,
// as MediaExtractor's is (media_extractor.cpp), and a picture becomes a
// Bitmap. Exceptions and messages are Android's
// (frameworks/base/media/jni/android_media_MediaMetadataRetriever.cpp).
// Still images (HEIF, AVIF) have no reader: the file is refused.

#include <jni.h>

#include <android/log.h>

#include <algorithm>
#include <cmath>
#include <memory>
#include <mutex>
#include <string>

#include "media_common.h"
#include "native_held.h"

namespace andruna_media {
namespace {

constexpr const char* kTag = "MediaMetadataRetrieverJNI";
constexpr const char* kIllegalState = "java/lang/IllegalStateException";
constexpr const char* kIllegalArgument = "java/lang/IllegalArgumentException";
// The key of the embedded picture in the host's answer; the others are
// METADATA_KEY_* in decimal.
constexpr const char* kPicture = "picture";

jfieldID gContext;
jfieldID gDescriptor;
jclass gBitmap;
jmethodID gCreateBitmap;
jmethodID gCreateScaled;
jmethodID gCopyPixels;
jmethodID gCopy;
jclass gConfig;
jobject gArgb8888;
jobject gRgb565;
jfieldID gPreferred;
jfieldID gActual;
jclass gList;
jmethodID gListInit;
jmethodID gListAdd;

struct Retriever {
    ~Retriever() { close(); }

    void close() {
        if (h) andruna_extractor_close(h);
        h = 0;
        src.reset();
        said.clear();
        asked = false;
    }

    std::mutex mu;
    // Of a data source; 0 before one was set.
    uint64_t h = 0;
    std::unique_ptr<Source> src;
    // What the file says of itself, once it was asked for.
    bool asked = false;
    std::vector<Entry> said;
};

andruna::Held<Retriever> need(JNIEnv* env, jobject thiz) {
    auto r = andruna::heldOf<Retriever>(env, thiz, gContext);
    if (!r) throwIt(env, kIllegalState, "No retriever available");
    return r;
}

void init(JNIEnv*, jclass) {}

void setup(JNIEnv* env, jobject thiz) {
    andruna::setHeld(env, thiz, gContext, std::make_shared<Retriever>());
}

void release(JNIEnv* env, jobject thiz) {
    const auto r = andruna::takeHeld<Retriever>(env, thiz, gContext);
    if (!r) return;
    std::lock_guard<std::mutex> g(r->mu);
    r->close();
}

bool open(Retriever* r, std::unique_ptr<Source> src) {
    std::lock_guard<std::mutex> g(r->mu);
    r->close();
    if (!andruna_codec_available() || !src) return false;
    const int64_t size = src->size();
    if (size <= 0 || andruna_extractor_create(size, &r->h) != 0) {
        r->h = 0;
        return false;
    }
    r->src = std::move(src);
    if (extractorRun(r->h, ANDRUNA_EXTRACTOR_OPEN, 0, r->src.get()) == 0) return true;
    r->close();
    return false;
}

// UNKNOWN_ERROR, which Android's service has for data it cannot read.
void refused(JNIEnv* env, const char* what) {
    const std::string s = std::string(what) + " failed: status = 0x80000000";
    throwIt(env, "java/lang/RuntimeException", s.c_str());
}

void dataSourceUrl(JNIEnv* env, jobject thiz, jobject, jstring path, jobjectArray keys,
                   jobjectArray values) {
    const auto r = need(env, thiz);
    if (!r) return;
    if (!path) {
        throwIt(env, kIllegalArgument, "Null pointer");
        return;
    }
    const char* s = env->GetStringUTFChars(path, nullptr);
    if (!s) return;
    const std::string uri = s;
    env->ReleaseStringUTFChars(path, s);
    if (uri.rfind("mem://", 0) == 0) {
        throwIt(env, kIllegalArgument, "Invalid pathname");
        return;
    }
    if (!open(r, uriSource(env, uri, headerPairs(env, keys, values)))) {
        refused(env, "setDataSource");
    }
}

void dataSourceFd(JNIEnv* env, jobject thiz, jobject fileDescriptor, jlong offset, jlong length) {
    const auto r = need(env, thiz);
    if (!r) return;
    const int fd = fileDescriptor ? env->GetIntField(fileDescriptor, gDescriptor) : -1;
    if (fd < 0 || offset < 0 || length < 0) {
        throwIt(env, kIllegalArgument, nullptr);
        return;
    }
    // MediaMetadataRetriever passes 0x7ffffffffffffff for "to the end of
    // the file".
    const int64_t len = length >= (int64_t(1) << 50) ? -1 : int64_t(length);
    if (!open(r, fdSource(fd, offset, len))) refused(env, "setDataSource");
}

void dataSourceCallback(JNIEnv* env, jobject thiz, jobject ds) {
    const auto r = need(env, thiz);
    if (!r) return;
    if (!ds) {
        throwIt(env, kIllegalArgument, nullptr);
        return;
    }
    if (!open(r, callbackSource(env, ds))) refused(env, "setDataSourceCallback");
}

// The host's answer for a key, or null. Holds r->mu.
const Entry* said(Retriever* r, const std::string& key) {
    if (!r->h) return nullptr;
    if (!r->asked) {
        r->asked = true;
        if (extractorRun(r->h, ANDRUNA_EXTRACTOR_METADATA, 0, r->src.get()) != 0) return nullptr;
        const int32_t n = andruna_extractor_format(r->h, ANDRUNA_TRACK_METADATA, nullptr, 0);
        if (n <= 0) return nullptr;
        Bytes f(static_cast<size_t>(n));
        andruna_extractor_format(r->h, ANDRUNA_TRACK_METADATA, f.data(), uint32_t(f.size()));
        r->said = parseFormat(f.data(), f.size());
    }
    for (const Entry& e : r->said) {
        if (e.key == key) return &e;
    }
    return nullptr;
}

jstring extractMetadata(JNIEnv* env, jobject thiz, jint key) {
    const auto r = need(env, thiz);
    if (!r) return nullptr;
    std::string text;
    {
        std::lock_guard<std::mutex> g(r->mu);
        const Entry* e = said(r, std::to_string(key));
        if (!e) return nullptr;
        text.assign(e->value.begin(), e->value.end());
    }
    return env->NewStringUTF(text.c_str());
}

jbyteArray embeddedPicture(JNIEnv* env, jobject thiz, jint) {
    const auto r = need(env, thiz);
    if (!r) return nullptr;
    std::lock_guard<std::mutex> g(r->mu);
    const Entry* e = said(r, kPicture);
    if (!e) return nullptr;
    const jsize n = jsize(e->value.size());
    jbyteArray a = env->NewByteArray(n);
    if (a) env->SetByteArrayRegion(a, 0, n, reinterpret_cast<const jbyte*>(e->value.data()));
    return a;
}

// A decoded picture: rows of R, G, B, A.
struct Picture {
    int32_t width = 0;
    int32_t height = 0;
    Bytes pixels;
};

bool decode(Retriever* r, uint32_t op, int64_t arg, Picture& out) {
    std::lock_guard<std::mutex> g(r->mu);
    if (!r->h || extractorRun(r->h, op, arg, r->src.get()) != 0) return false;
    const int32_t n = andruna_extractor_format(r->h, ANDRUNA_TRACK_PICTURE, nullptr, 0);
    if (n <= 0) return false;
    Bytes f(static_cast<size_t>(n));
    andruna_extractor_format(r->h, ANDRUNA_TRACK_PICTURE, f.data(), uint32_t(f.size()));
    out.width = int32_t(formatInt(f, "width", 0));
    out.height = int32_t(formatInt(f, "height", 0));
    if (out.width <= 0 || out.height <= 0) return false;
    out.pixels.resize(size_t(out.width) * size_t(out.height) * 4);
    return andruna_extractor_picture(r->h, out.pixels.data(), out.pixels.size()) ==
           int64_t(out.pixels.size());
}

// Whether the app asks for RGB_565; every other configuration gives
// ARGB_8888.
bool wants565(JNIEnv* env, jobject params) {
    if (!params) return false;
    jobject c = env->GetObjectField(params, gPreferred);
    const bool yes = c && env->IsSameObject(c, gRgb565);
    env->DeleteLocalRef(c);
    return yes;
}

void setActual(JNIEnv* env, jobject params, bool rgb565) {
    if (params) env->SetObjectField(params, gActual, rgb565 ? gRgb565 : gArgb8888);
}

// The picture as a Bitmap, scaled into `dstW` x `dstH` when both are
// positive; null when there is no memory for it.
jobject toBitmap(JNIEnv* env, Picture& p, jint dstW, jint dstH, bool rgb565) {
    jobject b = env->CallStaticObjectMethod(gBitmap, gCreateBitmap, p.width, p.height, gArgb8888);
    jobject pixels =
            b && !env->ExceptionCheck() ? directBuffer(env, p.pixels.data(), int64_t(p.pixels.size())) : nullptr;
    if (!pixels) {
        env->ExceptionClear();
        __android_log_print(ANDROID_LOG_ERROR, kTag, "no bitmap of %dx%d", p.width, p.height);
        return nullptr;
    }
    env->CallVoidMethod(b, gCopyPixels, pixels);
    env->DeleteLocalRef(pixels);
    if (!env->ExceptionCheck() && rgb565) {
        jobject c = env->CallObjectMethod(b, gCopy, gRgb565, jboolean(JNI_TRUE));
        env->DeleteLocalRef(b);
        b = c;
    }
    if (dstW > 0 && dstH > 0 && b && !env->ExceptionCheck()) {
        const float w = float(p.width), h = float(p.height);
        const float factor = std::min(float(dstW) / w, float(dstH) / h);
        const jint toW = jint(std::round(w * factor)), toH = jint(std::round(h * factor));
        if (toW != p.width || toH != p.height) {
            jobject s = env->CallStaticObjectMethod(gBitmap, gCreateScaled, b, toW, toH,
                                                    jboolean(JNI_TRUE));
            env->DeleteLocalRef(b);
            b = s;
        }
    }
    return b;
}

jobject frameAtTime(JNIEnv* env, jobject thiz, jlong timeUs, jint option, jint width, jint height,
                    jobject params) {
    const auto r = need(env, thiz);
    if (!r) return nullptr;
    Picture p;
    if (option < 0 || option > 3 ||
        !decode(r, ANDRUNA_EXTRACTOR_PICTURE + uint32_t(option), timeUs, p)) {
        __android_log_print(ANDROID_LOG_WARN, kTag, "no picture at %lld us (option %d)",
                            static_cast<long long>(timeUs), option);
        return nullptr;
    }
    const bool rgb565 = wants565(env, params);
    setActual(env, params, rgb565);
    return toBitmap(env, p, width, height, rgb565);
}

jobject framesAtIndex(JNIEnv* env, jobject thiz, jint first, jint count, jobject params) {
    const auto r = need(env, thiz);
    if (!r) return nullptr;
    const bool rgb565 = wants565(env, params);
    setActual(env, params, rgb565);
    jobject list = env->NewObject(gList, gListInit);
    if (!list) return nullptr;
    jint i = 0;
    for (; i < count; ++i) {
        Picture p;
        if (!decode(r, ANDRUNA_EXTRACTOR_NTH_PICTURE, int64_t(first) + i, p)) break;
        jobject b = toBitmap(env, p, -1, -1, rgb565);
        if (env->ExceptionCheck()) return nullptr;
        env->CallBooleanMethod(list, gListAdd, b);
        env->DeleteLocalRef(b);
    }
    if (i > 0) return list;
    env->DeleteLocalRef(list);
    throwIt(env, kIllegalState, "No frames from retriever");
    return nullptr;
}

// No data source has still images, so there is none at any index.
jobject imageAtIndex(JNIEnv* env, jobject thiz, jint, jobject) {
    need(env, thiz);
    return nullptr;
}

jobject thumbnailAtIndex(JNIEnv* env, jobject thiz, jint, jobject, jint, jint) {
    need(env, thiz);
    return nullptr;
}

#define M(name, sig, fn) {name, sig, reinterpret_cast<void*>(fn)}
#define BITMAP "Landroid/graphics/Bitmap;"
#define PARAMS "Landroid/media/MediaMetadataRetriever$BitmapParams;"
const JNINativeMethod kMethods[] = {
        M("_setDataSource",
          "(Landroid/os/IBinder;Ljava/lang/String;[Ljava/lang/String;[Ljava/lang/String;)V",
          dataSourceUrl),
        M("_setDataSource", "(Ljava/io/FileDescriptor;JJ)V", dataSourceFd),
        M("_setDataSource", "(Landroid/media/MediaDataSource;)V", dataSourceCallback),
        M("nativeExtractMetadata", "(I)Ljava/lang/String;", extractMetadata),
        M("_getFrameAtTime", "(JIII" PARAMS ")" BITMAP, frameAtTime),
        M("_getFrameAtIndex", "(II" PARAMS ")Ljava/util/List;", framesAtIndex),
        M("_getImageAtIndex", "(I" PARAMS ")" BITMAP, imageAtIndex),
        M("getThumbnailImageAtIndex", "(I" PARAMS "II)" BITMAP, thumbnailAtIndex),
        M("getEmbeddedPicture", "(I)[B", embeddedPicture),
        M("release", "()V", release),
        M("native_finalize", "()V", release),
        M("native_init", "()V", init),
        M("native_setup", "()V", setup),
};
#undef BITMAP
#undef M

jclass globalClass(JNIEnv* env, const char* name) {
    jclass c = env->FindClass(name);
    return c ? static_cast<jclass>(env->NewGlobalRef(c)) : nullptr;
}

jobject config(JNIEnv* env, const char* name) {
    jfieldID f = env->GetStaticFieldID(gConfig, name, "Landroid/graphics/Bitmap$Config;");
    return f ? env->NewGlobalRef(env->GetStaticObjectField(gConfig, f)) : nullptr;
}

}  // namespace

int registerMediaMetadataRetriever(JNIEnv* env) {
    jclass cls = env->FindClass("android/media/MediaMetadataRetriever");
    jclass fd = cls ? env->FindClass("java/io/FileDescriptor") : nullptr;
    jclass params =
            fd ? env->FindClass("android/media/MediaMetadataRetriever$BitmapParams") : nullptr;
    if (!params || !(gBitmap = globalClass(env, "android/graphics/Bitmap")) ||
        !(gConfig = globalClass(env, "android/graphics/Bitmap$Config")) ||
        !(gList = globalClass(env, "java/util/ArrayList"))) {
        env->ExceptionClear();
        return -1;
    }
    constexpr const char* kConfig = "Landroid/graphics/Bitmap$Config;";
    const bool found =
            (gContext = env->GetFieldID(cls, "mNativeContext", "J")) &&
            (gDescriptor = env->GetFieldID(fd, "descriptor", "I")) &&
            (gPreferred = env->GetFieldID(params, "inPreferredConfig", kConfig)) &&
            (gActual = env->GetFieldID(params, "outActualConfig", kConfig)) &&
            (gCreateBitmap = env->GetStaticMethodID(
                     gBitmap, "createBitmap",
                     "(IILandroid/graphics/Bitmap$Config;)Landroid/graphics/Bitmap;")) &&
            (gCreateScaled = env->GetStaticMethodID(
                     gBitmap, "createScaledBitmap",
                     "(Landroid/graphics/Bitmap;IIZ)Landroid/graphics/Bitmap;")) &&
            (gCopyPixels =
                     env->GetMethodID(gBitmap, "copyPixelsFromBuffer", "(Ljava/nio/Buffer;)V")) &&
            (gCopy = env->GetMethodID(gBitmap, "copy",
                                      "(Landroid/graphics/Bitmap$Config;Z)"
                                      "Landroid/graphics/Bitmap;")) &&
            (gArgb8888 = config(env, "ARGB_8888")) && (gRgb565 = config(env, "RGB_565")) &&
            (gListInit = env->GetMethodID(gList, "<init>", "()V")) &&
            (gListAdd = env->GetMethodID(gList, "add", "(Ljava/lang/Object;)Z"));
    if (!found) {
        env->ExceptionClear();
        return -1;
    }
    for (const JNINativeMethod& m : kMethods) {
        if (env->RegisterNatives(cls, &m, 1) < 0) {
            env->ExceptionClear();
            __android_log_print(ANDROID_LOG_WARN, kTag, "%s%s not registered", m.name, m.signature);
        }
    }
    return 0;
}

}  // namespace andruna_media
