// Andruna: libcamera2ndk.so, the NDK's camera library (ADR 0198), on a PC
// whose cameras have hardware level LEGACY (ADR 0156).
//
// The NDK does not list such cameras: NdkCameraManager.h tells apps to
// expect fewer than CameraManager#getCameraIdList gives them, since it
// "does not support some legacy camera hardware". So there is no camera to
// open here, no device and therefore no request and no session: what takes
// one refuses its argument, as AOSP's does for null. What an app makes
// without a camera works: the manager and its callbacks (never called, no
// camera comes or goes), outputs, targets, and the metadata of a Java
// CameraCharacteristics or CaptureResult.

#include <camera/NdkCameraCaptureSession.h>
#include <camera/NdkCameraDevice.h>
#include <camera/NdkCameraManager.h>
#include <camera/NdkCameraMetadata.h>
#include <camera/NdkCaptureRequest.h>
#include <system/camera_metadata.h>

#include <set>
#include <vector>

#include "camera2_metadata.h"

// ---------------------------------------------------------------------
// The manager

struct ACameraManager {};

namespace {

bool complete(const ACameraManager_AvailabilityCallbacks* c) {
    return c != nullptr && c->onCameraAvailable != nullptr && c->onCameraUnavailable != nullptr;
}

bool complete(const ACameraManager_ExtendedAvailabilityCallbacks* c) {
    if (c == nullptr || !complete(&c->availabilityCallbacks) ||
        c->onCameraAccessPrioritiesChanged == nullptr) {
        return false;
    }
    for (const void* r : c->reserved) {
        if (r != nullptr) return false;
    }
    return true;
}

template <typename T>
camera_status_t accept(const ACameraManager* manager, const T* callbacks) {
    return manager != nullptr && complete(callbacks) ? ACAMERA_OK : ACAMERA_ERROR_INVALID_PARAMETER;
}

}  // namespace

ACameraManager* ACameraManager_create() {
    return new ACameraManager();
}

void ACameraManager_delete(ACameraManager* manager) {
    delete manager;
}

camera_status_t ACameraManager_getCameraIdList(ACameraManager* manager, ACameraIdList** list) {
    if (manager == nullptr || list == nullptr) return ACAMERA_ERROR_INVALID_PARAMETER;
    *list = new ACameraIdList{0, new const char*[0]};
    return ACAMERA_OK;
}

void ACameraManager_deleteCameraIdList(ACameraIdList* list) {
    if (list == nullptr) return;
    delete[] list->cameraIds;
    delete list;
}

camera_status_t ACameraManager_registerAvailabilityCallback(
        ACameraManager* manager, const ACameraManager_AvailabilityCallbacks* callbacks) {
    return accept(manager, callbacks);
}

camera_status_t ACameraManager_unregisterAvailabilityCallback(
        ACameraManager* manager, const ACameraManager_AvailabilityCallbacks* callbacks) {
    return accept(manager, callbacks);
}

camera_status_t ACameraManager_registerExtendedAvailabilityCallback(
        ACameraManager* manager, const ACameraManager_ExtendedAvailabilityCallbacks* callbacks) {
    return accept(manager, callbacks);
}

camera_status_t ACameraManager_unregisterExtendedAvailabilityCallback(
        ACameraManager* manager, const ACameraManager_ExtendedAvailabilityCallbacks* callbacks) {
    return accept(manager, callbacks);
}

// Every id is one that does not exist.
camera_status_t ACameraManager_getCameraCharacteristics(ACameraManager*, const char*,
                                                        ACameraMetadata**) {
    return ACAMERA_ERROR_INVALID_PARAMETER;
}

camera_status_t ACameraManager_openCamera(ACameraManager*, const char*,
                                          ACameraDevice_StateCallbacks*, ACameraDevice**) {
    return ACAMERA_ERROR_INVALID_PARAMETER;
}

camera_status_t ACameraManager_isCameraDeviceSharingSupported(ACameraManager*, const char*, bool*) {
    return ACAMERA_ERROR_INVALID_PARAMETER;
}

camera_status_t ACameraManager_openSharedCamera(ACameraManager* manager, const char* id,
                                                ACameraDevice_StateCallbacks* callbacks,
                                                ACameraDevice** device, bool* primary) {
    if (manager == nullptr || id == nullptr || callbacks == nullptr || device == nullptr ||
        primary == nullptr) {
        return ACAMERA_ERROR_INVALID_PARAMETER;
    }
    return ACAMERA_ERROR_UNSUPPORTED_OPERATION;
}

// ---------------------------------------------------------------------
// Metadata: a copy of a Java object's, in the NDK's formats

struct ACameraMetadata {
    // Takes `data`.
    ACameraMetadata(camera_metadata_t* data, bool characteristics)
        : data(data), characteristics(characteristics) {
        for (size_t i = 0; i < get_camera_metadata_entry_count(data); i++) {
            camera_metadata_ro_entry_t e;
            if (get_camera_metadata_ro_entry(data, i, &e) == 0) tags.push_back(e.tag);
        }
    }
    ACameraMetadata(const ACameraMetadata&) = delete;
    ACameraMetadata& operator=(const ACameraMetadata&) = delete;
    ~ACameraMetadata() { free_camera_metadata(data); }

    camera_metadata_t* const data;
    const bool characteristics;
    std::vector<uint32_t> tags;
};

namespace {

constexpr int32_t kBlob = 0x21;   // HAL_PIXEL_FORMAT_BLOB
constexpr int32_t kJpeg = 0x100;  // AIMAGE_FORMAT_JPEG

// Copies `from`'s entries to `to`; the stream lists of characteristics as
// AOSP's filters give them: no input streams, and the camera's BLOB format
// is AIMAGE_FORMAT_JPEG (in the durations beside it).
bool translate(camera_metadata_t* to, const camera_metadata_t* from) {
    for (size_t i = 0; i < get_camera_metadata_entry_count(from); i++) {
        camera_metadata_ro_entry_t e;
        if (get_camera_metadata_ro_entry(from, i, &e) != 0) return false;
        const void* data = e.data.u8;
        size_t count = e.count;
        std::vector<int32_t> streams;
        std::vector<int64_t> durations;
        switch (e.tag) {
            case ANDROID_SCALER_AVAILABLE_STREAM_CONFIGURATIONS:
                for (size_t k = 0; k + 4 <= e.count; k += 4) {
                    const int32_t* s = e.data.i32 + k;
                    if (s[3] == ANDROID_SCALER_AVAILABLE_STREAM_CONFIGURATIONS_INPUT) continue;
                    streams.insert(streams.end(), {s[0] == kBlob ? kJpeg : s[0], s[1], s[2], s[3]});
                }
                data = streams.data();
                count = streams.size();
                break;
            case ANDROID_SCALER_AVAILABLE_MIN_FRAME_DURATIONS:
            case ANDROID_SCALER_AVAILABLE_STALL_DURATIONS:
                for (size_t k = 0; k + 4 <= e.count; k += 4) {
                    const int64_t* d = e.data.i64 + k;
                    durations.insert(durations.end(), d, d + 4);
                    if (d[0] == kBlob) durations.insert(durations.end(), {kJpeg, d[1], d[2], d[3]});
                }
                data = durations.data();
                count = durations.size();
                break;
            default:
                break;
        }
        if (add_camera_metadata_entry(to, e.tag, data, count) != 0) return false;
    }
    return true;
}

// The metadata of `object`, a `kind`; null when it is something else.
camera_metadata_t* metadata_of(JNIEnv* env, jobject object, const char* kind) {
    jclass cls = env->FindClass(kind);
    if (cls == nullptr) return nullptr;
    const bool is = env->IsInstanceOf(object, cls);
    jmethodID get = is ? env->GetMethodID(cls, "getNativeMetadataPtr", "()J") : nullptr;
    env->DeleteLocalRef(cls);
    if (get == nullptr) return nullptr;
    const jlong ptr = env->CallLongMethod(object, get);
    return ptr == 0 ? nullptr : andruna_camera2_metadata_copy(ptr);
}

}  // namespace

ACameraMetadata* ACameraMetadata_fromCameraMetadata(JNIEnv* env, jobject object) {
    if (env == nullptr || object == nullptr) return nullptr;
    if (camera_metadata_t* result =
                metadata_of(env, object, "android/hardware/camera2/CaptureResult")) {
        return new ACameraMetadata(result, false);
    }
    camera_metadata_t* raw =
            metadata_of(env, object, "android/hardware/camera2/CameraCharacteristics");
    if (raw == nullptr) return nullptr;
    // Room for each duration twice.
    camera_metadata_t* m = allocate_camera_metadata(get_camera_metadata_entry_count(raw),
                                                    2 * get_camera_metadata_data_count(raw));
    const bool ok = m != nullptr && translate(m, raw);
    free_camera_metadata(raw);
    if (!ok) {
        free_camera_metadata(m);
        return nullptr;
    }
    return new ACameraMetadata(m, true);
}

ACameraMetadata* ACameraMetadata_copy(const ACameraMetadata* src) {
    if (src == nullptr) return nullptr;
    camera_metadata_t* data = clone_camera_metadata(src->data);
    return data == nullptr ? nullptr : new ACameraMetadata(data, src->characteristics);
}

void ACameraMetadata_free(ACameraMetadata* metadata) {
    delete metadata;
}

camera_status_t ACameraMetadata_getConstEntry(const ACameraMetadata* metadata, uint32_t tag,
                                              ACameraMetadata_const_entry* entry) {
    if (metadata == nullptr || entry == nullptr) return ACAMERA_ERROR_INVALID_PARAMETER;
    camera_metadata_ro_entry_t e;
    if (find_camera_metadata_ro_entry(metadata->data, tag, &e) != 0 || e.count == 0) {
        return ACAMERA_ERROR_METADATA_NOT_FOUND;
    }
    entry->tag = tag;
    entry->type = e.type;
    entry->count = static_cast<uint32_t>(e.count);
    entry->data.u8 = e.data.u8;
    return ACAMERA_OK;
}

camera_status_t ACameraMetadata_getAllTags(const ACameraMetadata* metadata, int32_t* count,
                                           const uint32_t** tags) {
    if (metadata == nullptr || count == nullptr || tags == nullptr) {
        return ACAMERA_ERROR_INVALID_PARAMETER;
    }
    *count = static_cast<int32_t>(metadata->tags.size());
    *tags = metadata->tags.data();
    return ACAMERA_OK;
}

camera_status_t ACameraMetadata_getTagFromName(const ACameraMetadata* metadata, const char* name,
                                               uint32_t* tag) {
    if (metadata == nullptr || name == nullptr || tag == nullptr) {
        return ACAMERA_ERROR_INVALID_PARAMETER;
    }
    return andruna_camera2_tag_from_name(name, tag) ? ACAMERA_OK : ACAMERA_ERROR_METADATA_NOT_FOUND;
}

bool ACameraMetadata_isLogicalMultiCamera(const ACameraMetadata*, size_t*, const char* const**) {
    return false;
}

// ---------------------------------------------------------------------
// Outputs and targets: windows to be given to a session or a request

struct ACaptureSessionOutput {
    ANativeWindow* window;
    bool shared;
    std::set<ANativeWindow*> more;
};

struct ACaptureSessionOutputContainer {
    std::set<ANativeWindow*> windows;
};

struct ACameraOutputTarget {
    ANativeWindow* window;
};

namespace {

camera_status_t new_output(ANativeWindow* window, bool shared, ACaptureSessionOutput** output) {
    if (window == nullptr || output == nullptr) return ACAMERA_ERROR_INVALID_PARAMETER;
    *output = new ACaptureSessionOutput{window, shared, {}};
    return ACAMERA_OK;
}

// Whether `window` may be added to or taken from `output`.
camera_status_t another_window(const ACaptureSessionOutput* output, const ANativeWindow* window) {
    if (output == nullptr || window == nullptr) return ACAMERA_ERROR_INVALID_PARAMETER;
    if (!output->shared) return ACAMERA_ERROR_INVALID_OPERATION;
    return output->window == window ? ACAMERA_ERROR_INVALID_PARAMETER : ACAMERA_OK;
}

}  // namespace

camera_status_t ACaptureSessionOutput_create(ANativeWindow* window,
                                             ACaptureSessionOutput** output) {
    return new_output(window, false, output);
}

camera_status_t ACaptureSessionSharedOutput_create(ANativeWindow* window,
                                                   ACaptureSessionOutput** output) {
    return new_output(window, true, output);
}

camera_status_t ACaptureSessionPhysicalOutput_create(ANativeWindow* window, const char* id,
                                                     ACaptureSessionOutput** output) {
    return id == nullptr ? ACAMERA_ERROR_INVALID_PARAMETER : new_output(window, false, output);
}

camera_status_t ACaptureSessionSharedOutput_add(ACaptureSessionOutput* output,
                                                ANativeWindow* window) {
    const camera_status_t s = another_window(output, window);
    if (s != ACAMERA_OK) return s;
    return output->more.insert(window).second ? ACAMERA_OK : ACAMERA_ERROR_INVALID_PARAMETER;
}

camera_status_t ACaptureSessionSharedOutput_remove(ACaptureSessionOutput* output,
                                                   ANativeWindow* window) {
    const camera_status_t s = another_window(output, window);
    if (s != ACAMERA_OK) return s;
    return output->more.erase(window) != 0 ? ACAMERA_OK : ACAMERA_ERROR_INVALID_PARAMETER;
}

void ACaptureSessionOutput_free(ACaptureSessionOutput* output) {
    delete output;
}

camera_status_t ACaptureSessionOutputContainer_create(ACaptureSessionOutputContainer** container) {
    if (container == nullptr) return ACAMERA_ERROR_INVALID_PARAMETER;
    *container = new ACaptureSessionOutputContainer();
    return ACAMERA_OK;
}

void ACaptureSessionOutputContainer_free(ACaptureSessionOutputContainer* container) {
    delete container;
}

camera_status_t ACaptureSessionOutputContainer_add(ACaptureSessionOutputContainer* container,
                                                   const ACaptureSessionOutput* output) {
    if (container == nullptr || output == nullptr) return ACAMERA_ERROR_INVALID_PARAMETER;
    container->windows.insert(output->window);
    return ACAMERA_OK;
}

camera_status_t ACaptureSessionOutputContainer_remove(ACaptureSessionOutputContainer* container,
                                                      const ACaptureSessionOutput* output) {
    if (container == nullptr || output == nullptr) return ACAMERA_ERROR_INVALID_PARAMETER;
    container->windows.erase(output->window);
    return ACAMERA_OK;
}

camera_status_t ACameraOutputTarget_create(ANativeWindow* window, ACameraOutputTarget** target) {
    if (window == nullptr || target == nullptr) return ACAMERA_ERROR_INVALID_PARAMETER;
    *target = new ACameraOutputTarget{window};
    return ACAMERA_OK;
}

void ACameraOutputTarget_free(ACameraOutputTarget* target) {
    delete target;
}

// ---------------------------------------------------------------------
// Devices, requests and sessions: none is ever made

#define NO_CAMERA(name, type, ...)                             \
    camera_status_t name(type* __VA_OPT__(, ) __VA_ARGS__) {   \
        return ACAMERA_ERROR_INVALID_PARAMETER;                \
    }

NO_CAMERA(ACameraDevice_close, ACameraDevice)
const char* ACameraDevice_getId(const ACameraDevice*) { return nullptr; }
NO_CAMERA(ACameraDevice_createCaptureRequest, const ACameraDevice, ACameraDevice_request_template,
          ACaptureRequest**)
NO_CAMERA(ACameraDevice_createCaptureRequest_withPhysicalIds, const ACameraDevice,
          ACameraDevice_request_template, const ACameraIdList*, ACaptureRequest**)
NO_CAMERA(ACameraDevice_createCaptureSession, ACameraDevice, const ACaptureSessionOutputContainer*,
          const ACameraCaptureSession_stateCallbacks*, ACameraCaptureSession**)
NO_CAMERA(ACameraDevice_createCaptureSessionWithSessionParameters, ACameraDevice,
          const ACaptureSessionOutputContainer*, const ACaptureRequest*,
          const ACameraCaptureSession_stateCallbacks*, ACameraCaptureSession**)
NO_CAMERA(ACameraDevice_isSessionConfigurationSupported, const ACameraDevice,
          const ACaptureSessionOutputContainer*)

ACaptureRequest* ACaptureRequest_copy(const ACaptureRequest*) { return nullptr; }
void ACaptureRequest_free(ACaptureRequest*) {}
NO_CAMERA(ACaptureRequest_addTarget, ACaptureRequest, const ACameraOutputTarget*)
NO_CAMERA(ACaptureRequest_removeTarget, ACaptureRequest, const ACameraOutputTarget*)
NO_CAMERA(ACaptureRequest_getAllTags, const ACaptureRequest, int32_t*, const uint32_t**)
NO_CAMERA(ACaptureRequest_getConstEntry, const ACaptureRequest, uint32_t,
          ACameraMetadata_const_entry*)
NO_CAMERA(ACaptureRequest_getConstEntry_physicalCamera, const ACaptureRequest, const char*,
          uint32_t, ACameraMetadata_const_entry*)
NO_CAMERA(ACaptureRequest_getUserContext, const ACaptureRequest, void**)
NO_CAMERA(ACaptureRequest_setUserContext, ACaptureRequest, void*)

#define NO_ENTRY(suffix, type)                                                          \
    NO_CAMERA(ACaptureRequest_setEntry_##suffix, ACaptureRequest, uint32_t, uint32_t,   \
              const type*)                                                              \
    NO_CAMERA(ACaptureRequest_setEntry_physicalCamera_##suffix, ACaptureRequest,        \
              const char*, uint32_t, uint32_t, const type*)

NO_ENTRY(u8, uint8_t)
NO_ENTRY(i32, int32_t)
NO_ENTRY(float, float)
NO_ENTRY(i64, int64_t)
NO_ENTRY(double, double)
NO_ENTRY(rational, ACameraMetadata_rational)

void ACameraCaptureSession_close(ACameraCaptureSession*) {}
NO_CAMERA(ACameraCaptureSession_getDevice, ACameraCaptureSession, ACameraDevice**)
NO_CAMERA(ACameraCaptureSession_stopRepeating, ACameraCaptureSession)
NO_CAMERA(ACameraCaptureSession_abortCaptures, ACameraCaptureSession)
NO_CAMERA(ACameraCaptureSession_setWindowPreparedCallback, ACameraCaptureSession, void*,
          ACameraCaptureSession_prepareCallback)
NO_CAMERA(ACameraCaptureSession_prepareWindow, ACameraCaptureSession, ANativeWindow*)
NO_CAMERA(ACameraCaptureSession_updateSharedOutput, ACameraCaptureSession, ACaptureSessionOutput*)

#define NO_CAPTURE(name, callbacks) \
    NO_CAMERA(name, ACameraCaptureSession, callbacks*, int, ACaptureRequest**, int*)

NO_CAPTURE(ACameraCaptureSession_capture, ACameraCaptureSession_captureCallbacks)
NO_CAPTURE(ACameraCaptureSession_captureV2, ACameraCaptureSession_captureCallbacksV2)
NO_CAPTURE(ACameraCaptureSession_logicalCamera_capture,
           ACameraCaptureSession_logicalCamera_captureCallbacks)
NO_CAPTURE(ACameraCaptureSession_logicalCamera_captureV2,
           ACameraCaptureSession_logicalCamera_captureCallbacksV2)
NO_CAPTURE(ACameraCaptureSession_setRepeatingRequest, ACameraCaptureSession_captureCallbacks)
NO_CAPTURE(ACameraCaptureSession_setRepeatingRequestV2, ACameraCaptureSession_captureCallbacksV2)
NO_CAPTURE(ACameraCaptureSession_logicalCamera_setRepeatingRequest,
           ACameraCaptureSession_logicalCamera_captureCallbacks)
NO_CAPTURE(ACameraCaptureSession_logicalCamera_setRepeatingRequestV2,
           ACameraCaptureSession_logicalCamera_captureCallbacksV2)

NO_CAMERA(ACameraCaptureSessionShared_startStreaming, ACameraCaptureSession,
          ACameraCaptureSession_captureCallbacksV2*, int, ANativeWindow**, int*)
NO_CAMERA(ACameraCaptureSessionShared_logicalCamera_startStreaming, ACameraCaptureSession,
          ACameraCaptureSession_logicalCamera_captureCallbacksV2*, int, ANativeWindow**, int*)
NO_CAMERA(ACameraCaptureSessionShared_stopStreaming, ACameraCaptureSession)
