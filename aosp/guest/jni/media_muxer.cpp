// Andruna: android.media.MediaMuxer's natives on the host's MPEG-4 writer
// (ADR 0258; aosp/guest/media/andruna_muxer.h), with the exceptions of
// AOSP's android_media_MediaMuxer.cpp. The class's own state checks are in
// Java. WebM, HEIF and Ogg files are not written: the constructor throws,
// as for a format a device does not know.

#include <fcntl.h>
#include <jni.h>
#include <unistd.h>

#include <android/log.h>

#include <memory>
#include <mutex>

#include "andruna_muxer.h"
#include "media_common.h"

namespace andruna_media {
namespace {

constexpr const char* kTag = "MediaMuxer-JNI";

struct Muxer {
    std::mutex mu;
    uint64_t h = 0;
    int fd = -1;  // the muxer's own duplicate

    ~Muxer() {
        if (h) andruna_muxer_close(h);
        if (fd >= 0) close(fd);
    }
};

Muxer* get(jlong object) { return reinterpret_cast<Muxer*>(static_cast<intptr_t>(object)); }

Muxer* need(JNIEnv* env, jlong object) {
    if (object == 0) {
        throwIt(env, "java/lang/IllegalStateException", "Muxer was not set up correctly");
    }
    return get(object);
}

jlong setup(JNIEnv* env, jclass, jobject descriptor, jint format) {
    if (descriptor == nullptr) {
        throwIt(env, "java/lang/IllegalArgumentException", "Invalid file descriptor");
        return 0;
    }
    const int given = env->GetIntField(
            descriptor, env->GetFieldID(env->GetObjectClass(descriptor), "descriptor", "I"));
    const int flags = fcntl(given, F_GETFL);
    if (flags == -1) {
        throwIt(env, "java/lang/IllegalArgumentException", "Invalid file descriptor");
        return 0;
    }
    if ((flags & (O_RDWR | O_WRONLY)) == 0) {
        throwIt(env, "java/io/IOException",
                "File descriptor is not in read-write mode or write-only mode");
        return 0;
    }
    auto m = std::make_unique<Muxer>();
    m->fd = fcntl(given, F_DUPFD_CLOEXEC, 0);
    if (m->fd < 0 || andruna_muxer_create == nullptr ||
        andruna_muxer_create(uint32_t(format), &m->h) != 0) {
        throwIt(env, "java/lang/IllegalArgumentException", "Muxer creation failed");
        return 0;
    }
    return static_cast<jlong>(reinterpret_cast<intptr_t>(m.release()));
}

void release(JNIEnv*, jclass, jlong object) { delete get(object); }

jint addTrack(JNIEnv* env, jclass, jlong object, jobjectArray keys, jobjectArray values) {
    Muxer* m = need(env, object);
    if (!m) return -1;
    std::lock_guard<std::mutex> g(m->mu);
    Bytes f;
    if (!arraysToFormat(env, keys, values, f)) {
        throwIt(env, "java/lang/IllegalArgumentException", "the format cannot be read");
        return -1;
    }
    const int32_t r = andruna_muxer_add_track(m->h, f.data(), uint32_t(f.size()));
    if (r < 0) {
        __android_log_print(ANDROID_LOG_WARN, kTag, "no track of %s (%d)",
                            formatString(f, "mime").c_str(), r);
        throwIt(env, "java/lang/IllegalStateException", "Failed to add the track to the muxer");
        return -1;
    }
    return r;
}

void setOrientationHint(JNIEnv* env, jclass, jlong object, jint degrees) {
    Muxer* m = need(env, object);
    if (!m) return;
    std::lock_guard<std::mutex> g(m->mu);
    if (andruna_muxer_set_rotation(m->h, degrees) != 0) {
        throwIt(env, "java/lang/IllegalStateException", "Failed to set orientation hint");
    }
}

void setLocation(JNIEnv* env, jclass, jlong object, jint latitude, jint longitude) {
    Muxer* m = need(env, object);
    if (!m) return;
    std::lock_guard<std::mutex> g(m->mu);
    if (andruna_muxer_set_location(m->h, latitude, longitude) != 0) {
        throwIt(env, "java/lang/IllegalStateException", "Failed to set location");
    }
}

// The host's result, once its writes are in the app's file.
int32_t written(Muxer* m, int32_t r) {
    const int w = muxerFlush(m->h, m->fd);
    if (w < 0) __android_log_print(ANDROID_LOG_ERROR, kTag, "the file was not written: %d", w);
    return r < 0 ? r : w;
}

void start(JNIEnv* env, jclass, jlong object) {
    Muxer* m = need(env, object);
    if (!m) return;
    std::lock_guard<std::mutex> g(m->mu);
    if (written(m, andruna_muxer_start(m->h)) != 0) {
        throwIt(env, "java/lang/IllegalStateException", "Failed to start the muxer");
    }
}

void stop(JNIEnv* env, jclass, jlong object) {
    Muxer* m = need(env, object);
    if (!m) return;
    std::lock_guard<std::mutex> g(m->mu);
    if (written(m, andruna_muxer_stop(m->h)) != 0) {
        throwIt(env, "java/lang/IllegalStateException",
                "Error during stop(), muxer would have stopped already");
    }
}

void writeSampleData(JNIEnv* env, jclass, jlong object, jint track, jobject buf, jint offset,
                     jint size, jlong timeUs, jint flags) {
    Muxer* m = need(env, object);
    if (!m) return;
    auto* direct = static_cast<uint8_t*>(env->GetDirectBufferAddress(buf));
    Bytes copy;
    if (direct != nullptr) {
        if (offset < 0 || size < 0 ||
            env->GetDirectBufferCapacity(buf) < jlong(offset) + jlong(size)) {
            throwIt(env, "java/lang/IllegalArgumentException", "sample has a wrong size");
            return;
        }
        direct += offset;
    } else {
        jclass bb = env->FindClass("java/nio/ByteBuffer");
        auto array = static_cast<jbyteArray>(
                env->CallObjectMethod(buf, env->GetMethodID(bb, "array", "()[B")));
        if (env->ExceptionCheck()) return;
        if (array == nullptr) {
            throwIt(env, "java/lang/IllegalArgumentException", "byteArray is null");
            return;
        }
        if (offset < 0 || size < 0 || env->GetArrayLength(array) < jlong(offset) + jlong(size)) {
            throwIt(env, "java/lang/IllegalArgumentException", "sample has a wrong size");
            return;
        }
        copy.resize(size_t(size));
        env->GetByteArrayRegion(array, offset, size, reinterpret_cast<jbyte*>(copy.data()));
        direct = copy.data();
    }
    std::lock_guard<std::mutex> g(m->mu);
    if (track < 0 || written(m, andruna_muxer_write(m->h, uint32_t(track), direct, uint32_t(size),
                                                    timeUs, uint32_t(flags))) != 0) {
        throwIt(env, "java/lang/IllegalStateException", "writeSampleData returned an error");
    }
}

#define M(name, sig, fn) {name, sig, reinterpret_cast<void*>(fn)}
const JNINativeMethod kMethods[] = {
        M("nativeAddTrack", "(J[Ljava/lang/String;[Ljava/lang/Object;)I", addTrack),
        M("nativeSetOrientationHint", "(JI)V", setOrientationHint),
        M("nativeSetLocation", "(JII)V", setLocation),
        M("nativeStart", "(J)V", start),
        M("nativeWriteSampleData", "(JILjava/nio/ByteBuffer;IIJI)V", writeSampleData),
        M("nativeStop", "(J)V", stop),
        M("nativeSetup", "(Ljava/io/FileDescriptor;I)J", setup),
        M("nativeRelease", "(J)V", release),
};
#undef M

}  // namespace

int registerMediaMuxer(JNIEnv* env) {
    jclass cls = env->FindClass("android/media/MediaMuxer");
    if (!cls || env->RegisterNatives(cls, kMethods, sizeof(kMethods) / sizeof(kMethods[0])) < 0) {
        env->ExceptionClear();
        return -1;
    }
    return 0;
}

}  // namespace andruna_media
