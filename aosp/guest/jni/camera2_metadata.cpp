// Andruna: CameraMetadataNative's natives on libcamera_metadata (ADR 0156).
//
// AOSP's android_hardware_camera2_CameraMetadata.cpp keeps each metadata
// buffer in libcamera_client's CameraMetadata and asks the camera service
// for vendor tags through its C++ binder interface; Andruna builds neither
// (the camera service is in the app process, in Java: ADR 0156). These
// natives keep the same camera_metadata_t buffers (system/media's
// libcamera_metadata, with its tag tables) behind CameraMetadataNative's
// mMetadataPtr and behave as AOSP's do:
//
// - tags and types from libcamera_metadata's tables, names resolved by the
//   longest section prefix as CameraMetadata::getTagFromName does;
// - no vendor tags: the PC's cameras define none, so the vendor key list
//   is empty (null) and setupGlobalVendorTagDescriptor has nothing to set;
// - parcels: the metadata never crosses a process (the camera device is in
//   the app's process), so writing to or reading from a Parcel fails with
//   IllegalStateException, as AOSP's natives do when a parcel cannot hold
//   the buffer.
//
// CameraDeviceImpl's capture result queue (an FMQ the camera service
// shares) is not used: results come inline with each callback, so its
// reader is 0 and reading from it fails.

#include <errno.h>
#include <jni.h>
#include <nativehelper/JNIHelp.h>
#include <stdlib.h>
#include <string.h>

#include <memory>
#include <mutex>
#include <string>

#include <camera_metadata_hidden.h>
#include <system/camera_metadata.h>

#include "andruna_jni.h"
#include "camera2_metadata.h"

#undef LOG_TAG
#define LOG_TAG "AndrunaCameraMetadata"

namespace {

// One metadata buffer. CameraMetadataNative holds a
// std::shared_ptr<Metadata>* (AOSP holds a shared_ptr<CameraMetadata>*).
class Metadata {
public:
    Metadata() = default;
    Metadata(const Metadata& other) {
        std::lock_guard<std::mutex> g(other.mLock);
        if (other.mBuffer != nullptr) mBuffer = clone_camera_metadata(other.mBuffer);
    }
    ~Metadata() {
        if (mBuffer != nullptr) free_camera_metadata(mBuffer);
    }
    Metadata& operator=(const Metadata&) = delete;

    bool empty() const {
        std::lock_guard<std::mutex> g(mLock);
        return mBuffer == nullptr || get_camera_metadata_entry_count(mBuffer) == 0;
    }
    size_t count() const {
        std::lock_guard<std::mutex> g(mLock);
        return mBuffer == nullptr ? 0 : get_camera_metadata_entry_count(mBuffer);
    }
    size_t bytes() const {
        std::lock_guard<std::mutex> g(mLock);
        return mBuffer == nullptr ? 0 : get_camera_metadata_size(mBuffer);
    }
    metadata_vendor_id_t vendorId() const {
        std::lock_guard<std::mutex> g(mLock);
        return mBuffer == nullptr ? CAMERA_METADATA_INVALID_VENDOR_ID
                                  : get_camera_metadata_vendor_id(mBuffer);
    }
    void setVendorId(metadata_vendor_id_t id) {
        std::lock_guard<std::mutex> g(mLock);
        if (mBuffer == nullptr) mBuffer = allocate_camera_metadata(10, 0);
        if (mBuffer != nullptr) set_camera_metadata_vendor_id(mBuffer, id);
    }
    int typeOf(uint32_t tag) const {
        std::lock_guard<std::mutex> g(mLock);
        return get_local_camera_metadata_tag_type(tag, mBuffer);
    }
    // The entry's bytes; false when the tag has no entry.
    bool read(uint32_t tag, std::string* out, size_t typeSize) const {
        std::lock_guard<std::mutex> g(mLock);
        if (mBuffer == nullptr) return false;
        camera_metadata_ro_entry_t e;
        if (find_camera_metadata_ro_entry(mBuffer, tag, &e) != 0) return false;
        out->assign(reinterpret_cast<const char*>(e.data.u8), e.count * typeSize);
        return true;
    }
    // Replaces (or adds) the entry. 0, or -EINVAL / -ENOMEM.
    int write(uint32_t tag, const void* data, size_t count) {
        std::lock_guard<std::mutex> g(mLock);
        return writeLocked(tag, data, count);
    }
    camera_metadata_t* copy() const {
        std::lock_guard<std::mutex> g(mLock);
        return mBuffer == nullptr ? allocate_camera_metadata(0, 0) : clone_camera_metadata(mBuffer);
    }
    void erase(uint32_t tag) {
        std::lock_guard<std::mutex> g(mLock);
        if (mBuffer == nullptr) return;
        camera_metadata_entry_t e;
        if (find_camera_metadata_entry(mBuffer, tag, &e) == 0) {
            delete_camera_metadata_entry(mBuffer, e.index);
        }
    }
    // Every entry of `src` written into this one.
    void merge(const Metadata& src) {
        if (&src == this) return;
        std::scoped_lock g(mLock, src.mLock);
        if (src.mBuffer == nullptr) return;
        size_t n = get_camera_metadata_entry_count(src.mBuffer);
        for (size_t i = 0; i < n; i++) {
            camera_metadata_ro_entry_t e;
            if (get_camera_metadata_ro_entry(src.mBuffer, i, &e) != 0) return;
            writeLocked(e.tag, e.data.u8, e.count);
        }
    }

private:
    int writeLocked(uint32_t tag, const void* data, size_t count) {
        int type = get_local_camera_metadata_tag_type(tag, mBuffer);
        if (type < 0 || type >= NUM_TYPES) return -EINVAL;
        if (mBuffer == nullptr) {
            mBuffer = allocate_camera_metadata(16, 256);
            if (mBuffer == nullptr) return -ENOMEM;
        }
        camera_metadata_entry_t e;
        if (find_camera_metadata_entry(mBuffer, tag, &e) == 0) {
            delete_camera_metadata_entry(mBuffer, e.index);
        }
        const size_t dataSize = calculate_camera_metadata_entry_data_size(
                static_cast<uint8_t>(type), count);
        const size_t entries = get_camera_metadata_entry_count(mBuffer) + 1;
        const size_t used = get_camera_metadata_data_count(mBuffer) + dataSize;
        if (entries > get_camera_metadata_entry_capacity(mBuffer) ||
            used > get_camera_metadata_data_capacity(mBuffer)) {
            camera_metadata_t* bigger = allocate_camera_metadata(entries * 2, used * 2 + 64);
            if (bigger == nullptr) return -ENOMEM;
            if (append_camera_metadata(bigger, mBuffer) != 0) {
                free_camera_metadata(bigger);
                return -ENOMEM;
            }
            set_camera_metadata_vendor_id(bigger, get_camera_metadata_vendor_id(mBuffer));
            free_camera_metadata(mBuffer);
            mBuffer = bigger;
        }
        return add_camera_metadata_entry(mBuffer, tag, data, count) == 0 ? 0 : -EINVAL;
    }

    mutable std::mutex mLock;
    camera_metadata_t* mBuffer = nullptr;
};

using Shared = std::shared_ptr<Metadata>;

Shared* sharedOf(jlong ptr) {
    return reinterpret_cast<Shared*>(ptr);
}

Metadata* get(JNIEnv* env, jlong ptr) {
    Shared* s = sharedOf(ptr);
    if (s == nullptr || s->get() == nullptr) {
        jniThrowException(env, "java/lang/IllegalStateException",
                          "Metadata object was already closed");
        return nullptr;
    }
    return s->get();
}

// CameraMetadata::getTagFromName: the longest section name the key starts
// with, then the tag of that section with the rest of the name.
bool tagFromName(const char* name, uint32_t* tag) {
    const size_t nameLength = strlen(name);
    int section = -1;
    size_t sectionLength = 0;
    for (int i = 0; i < ANDROID_SECTION_COUNT; i++) {
        const char* s = camera_metadata_section_names[i];
        const size_t l = strlen(s);
        if (strncmp(name, s, l) == 0 && (section < 0 || l > sectionLength)) {
            section = i;
            sectionLength = l;
        }
    }
    if (section < 0 || sectionLength + 1 >= nameLength) return false;
    const char* tagName = name + sectionLength + 1;
    for (uint32_t t = camera_metadata_section_bounds[section][0];
         t < camera_metadata_section_bounds[section][1]; t++) {
        const char* n = get_camera_metadata_tag_name(t);
        if (n != nullptr && strcmp(n, tagName) == 0) {
            *tag = t;
            return true;
        }
    }
    return false;
}

jint tagFromKey(JNIEnv* env, jstring keyName) {
    if (keyName == nullptr) {
        jniThrowNullPointerException(env, "keyName");
        return 0;
    }
    const char* key = env->GetStringUTFChars(keyName, nullptr);
    if (key == nullptr) return 0;
    uint32_t tag = 0;
    if (!tagFromName(key, &tag)) {
        jniThrowExceptionFmt(env, "java/lang/IllegalArgumentException",
                             "Could not find tag for key '%s')", key);
    }
    env->ReleaseStringUTFChars(keyName, key);
    return static_cast<jint>(tag);
}

// ---- natives -----------------------------------------------------------

jlong allocate(JNIEnv*, jclass) {
    return reinterpret_cast<jlong>(new Shared(std::make_shared<Metadata>()));
}

jlong allocateCopy(JNIEnv* env, jclass, jlong other) {
    Metadata* m = get(env, other);
    if (m == nullptr) return 0;
    return reinterpret_cast<jlong>(new Shared(std::make_shared<Metadata>(*m)));
}

void update(JNIEnv* env, jclass, jlong dst, jlong src) {
    Metadata* d = get(env, dst);
    Metadata* s = get(env, src);
    // As AOSP: nothing is merged into or from an empty buffer.
    if (d == nullptr || s == nullptr || d->empty() || s->empty()) return;
    d->merge(*s);
}

void writeToParcel(JNIEnv* env, jclass, jobject parcel, jlong ptr) {
    if (get(env, ptr) == nullptr) return;
    if (parcel == nullptr) {
        jniThrowNullPointerException(env, "parcel");
        return;
    }
    jniThrowException(env, "java/lang/IllegalStateException",
                      "Failed to write to parcel: camera metadata stays in its process on "
                      "Andruna");
}

void readFromParcel(JNIEnv* env, jclass, jobject parcel, jlong ptr) {
    if (get(env, ptr) == nullptr) return;
    if (parcel == nullptr) {
        jniThrowNullPointerException(env, "parcel");
        return;
    }
    jniThrowException(env, "java/lang/IllegalStateException",
                      "Failed to read from parcel: camera metadata stays in its process on "
                      "Andruna");
}

void swap(JNIEnv*, jclass, jlong ptr, jlong other) {
    Shared* a = sharedOf(ptr);
    Shared* b = sharedOf(other);
    if (a != nullptr && b != nullptr) a->swap(*b);
}

void setVendorId(JNIEnv* env, jclass, jlong ptr, jlong vendorId) {
    Metadata* m = get(env, ptr);
    if (m != nullptr) m->setVendorId(static_cast<metadata_vendor_id_t>(vendorId));
}

void close(JNIEnv*, jclass, jlong ptr) {
    delete sharedOf(ptr);
}

jboolean isEmpty(JNIEnv* env, jclass, jlong ptr) {
    Metadata* m = get(env, ptr);
    return m == nullptr || m->empty() ? JNI_TRUE : JNI_FALSE;
}

jint entryCount(JNIEnv* env, jclass, jlong ptr) {
    Metadata* m = get(env, ptr);
    return m == nullptr ? 0 : static_cast<jint>(m->count());
}

jlong bufferSize(JNIEnv* env, jclass, jlong ptr) {
    Metadata* m = get(env, ptr);
    return m == nullptr ? 0 : static_cast<jlong>(m->bytes());
}

jbyteArray readValues(JNIEnv* env, jclass, jint tag, jlong ptr) {
    Metadata* m = get(env, ptr);
    if (m == nullptr) return nullptr;
    int type = m->typeOf(static_cast<uint32_t>(tag));
    if (type < 0 || type >= NUM_TYPES) {
        jniThrowExceptionFmt(env, "java/lang/IllegalArgumentException",
                             "Tag (%d) did not have a type", tag);
        return nullptr;
    }
    std::string bytes;
    if (!m->read(static_cast<uint32_t>(tag), &bytes, camera_metadata_type_size[type])) {
        return nullptr;
    }
    jbyteArray a = env->NewByteArray(static_cast<jsize>(bytes.size()));
    if (a == nullptr) return nullptr;
    env->SetByteArrayRegion(a, 0, static_cast<jsize>(bytes.size()),
                            reinterpret_cast<const jbyte*>(bytes.data()));
    return a;
}

void writeValues(JNIEnv* env, jclass, jint tag, jbyteArray src, jlong ptr) {
    Metadata* m = get(env, ptr);
    if (m == nullptr) return;
    int type = m->typeOf(static_cast<uint32_t>(tag));
    if (type < 0 || type >= NUM_TYPES) {
        jniThrowExceptionFmt(env, "java/lang/IllegalArgumentException",
                             "Tag (%d) did not have a type", tag);
        return;
    }
    if (src == nullptr) {
        m->erase(static_cast<uint32_t>(tag));
        return;
    }
    const size_t typeSize = camera_metadata_type_size[type];
    const jsize n = env->GetArrayLength(src);
    if (static_cast<size_t>(n) % typeSize != 0) {
        jniThrowException(env, "java/lang/IllegalArgumentException",
                          "Src byte array was poorly formed");
        return;
    }
    jbyte* data = env->GetByteArrayElements(src, nullptr);
    if (data == nullptr) return;
    int r = m->write(static_cast<uint32_t>(tag), data, static_cast<size_t>(n) / typeSize);
    env->ReleaseByteArrayElements(src, data, JNI_ABORT);
    if (r == -EINVAL) {
        jniThrowException(env, "java/lang/IllegalArgumentException",
                          "Src byte array was poorly formed");
    } else if (r != 0) {
        jniThrowException(env, "java/lang/IllegalStateException",
                          "Internal error while trying to update metadata");
    }
}

void dump(JNIEnv* env, jclass, jlong ptr) {
    Metadata* m = get(env, ptr);
    if (m != nullptr) {
        __android_log_print(ANDROID_LOG_DEBUG, LOG_TAG, "metadata: %zu entries, %zu bytes",
                            m->count(), m->bytes());
    }
}

jobject allVendorKeys(JNIEnv*, jclass, jlong, jclass) {
    // No vendor tags (AOSP returns null when there are none).
    return nullptr;
}

jint tagFromKeyLocal(JNIEnv* env, jclass, jlong, jstring keyName) {
    return tagFromKey(env, keyName);
}

jint typeFromTagLocal(JNIEnv* env, jclass, jlong ptr, jint tag) {
    Shared* s = sharedOf(ptr);
    metadata_vendor_id_t vendor =
            s != nullptr && s->get() != nullptr ? (*s)->vendorId() : CAMERA_METADATA_INVALID_VENDOR_ID;
    int type = get_local_camera_metadata_tag_type_vendor_id(static_cast<uint32_t>(tag), vendor);
    if (type == -1) {
        jniThrowExceptionFmt(env, "java/lang/IllegalArgumentException",
                             "Tag (%d) did not have a type", tag);
        return -1;
    }
    return type;
}

jint tagFromKeyStatic(JNIEnv* env, jclass, jstring keyName, jlong) {
    return tagFromKey(env, keyName);
}

jint typeFromTag(JNIEnv* env, jclass, jint tag, jlong vendorId) {
    int type = get_local_camera_metadata_tag_type_vendor_id(
            static_cast<uint32_t>(tag), static_cast<metadata_vendor_id_t>(vendorId));
    if (type == -1) {
        jniThrowExceptionFmt(env, "java/lang/IllegalArgumentException",
                             "Tag (%d) did not have a type", tag);
        return -1;
    }
    return type;
}

jint setupGlobalVendorTagDescriptor(JNIEnv*, jclass) {
    // The PC's cameras have no vendor tags: nothing to set up (OK).
    return 0;
}

const JNINativeMethod kMetadata[] = {
        {"nativeSetVendorId", "(JJ)V", reinterpret_cast<void*>(setVendorId)},
        {"nativeGetTagFromKey", "(Ljava/lang/String;J)I", reinterpret_cast<void*>(tagFromKeyStatic)},
        {"nativeGetTypeFromTag", "(IJ)I", reinterpret_cast<void*>(typeFromTag)},
        {"nativeSetupGlobalVendorTagDescriptor", "()I",
         reinterpret_cast<void*>(setupGlobalVendorTagDescriptor)},
        {"nativeAllocate", "()J", reinterpret_cast<void*>(allocate)},
        {"nativeAllocateCopy", "(J)J", reinterpret_cast<void*>(allocateCopy)},
        {"nativeUpdate", "(JJ)V", reinterpret_cast<void*>(update)},
        {"nativeIsEmpty", "(J)Z", reinterpret_cast<void*>(isEmpty)},
        {"nativeGetEntryCount", "(J)I", reinterpret_cast<void*>(entryCount)},
        {"nativeGetBufferSize", "(J)J", reinterpret_cast<void*>(bufferSize)},
        {"nativeClose", "(J)V", reinterpret_cast<void*>(close)},
        {"nativeSwap", "(JJ)V", reinterpret_cast<void*>(swap)},
        {"nativeGetTagFromKeyLocal", "(JLjava/lang/String;)I",
         reinterpret_cast<void*>(tagFromKeyLocal)},
        {"nativeGetTypeFromTagLocal", "(JI)I", reinterpret_cast<void*>(typeFromTagLocal)},
        {"nativeReadValues", "(IJ)[B", reinterpret_cast<void*>(readValues)},
        {"nativeWriteValues", "(I[BJ)V", reinterpret_cast<void*>(writeValues)},
        {"nativeDump", "(J)V", reinterpret_cast<void*>(dump)},
        {"nativeGetAllVendorKeys", "(JLjava/lang/Class;)Ljava/util/ArrayList;",
         reinterpret_cast<void*>(allVendorKeys)},
        {"nativeReadFromParcel", "(Landroid/os/Parcel;J)V", reinterpret_cast<void*>(readFromParcel)},
        {"nativeWriteToParcel", "(Landroid/os/Parcel;J)V", reinterpret_cast<void*>(writeToParcel)},
};

// ---- CameraDeviceImpl's result queue -------------------------------------

jlong createFmqReader(JNIEnv*, jclass, jobject) {
    // The in-process camera device sends every result inline: no queue.
    return 0;
}

jlong readResultMetadata(JNIEnv* env, jclass, jlong, jlong) {
    jniThrowException(env, "java/lang/IllegalStateException",
                      "The camera device has no result metadata queue");
    return 0;
}

void closeFmqReader(JNIEnv*, jclass, jlong) {}

const JNINativeMethod kDevice[] = {
        {"nativeCreateFMQReader", "(Landroid/os/Parcel;)J", reinterpret_cast<void*>(createFmqReader)},
        {"nativeReadResultMetadata", "(JJ)J", reinterpret_cast<void*>(readResultMetadata)},
        {"nativeClose", "(J)V", reinterpret_cast<void*>(closeFmqReader)},
};

}  // namespace

camera_metadata_t* andruna_camera2_metadata_copy(jlong ptr) {
    Shared* s = sharedOf(ptr);
    return s == nullptr || *s == nullptr ? nullptr : (*s)->copy();
}

bool andruna_camera2_tag_from_name(const char* name, uint32_t* tag) {
    return tagFromName(name, tag);
}

int register_andruna_camera2_metadata(JNIEnv* env) {
    andrunaRegisterNatives(env, "android/hardware/camera2/impl/CameraMetadataNative", kMetadata,
                           sizeof(kMetadata) / sizeof(kMetadata[0]));
    andrunaRegisterNatives(env, "android/hardware/camera2/impl/CameraDeviceImpl", kDevice,
                           sizeof(kDevice) / sizeof(kDevice[0]));
    return 0;
}
