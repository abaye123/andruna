// The NDK's camera library as an app uses it: see MainActivity.java.

#include <android/native_window_jni.h>
#include <camera/NdkCameraDevice.h>
#include <camera/NdkCameraManager.h>
#include <camera/NdkCameraMetadata.h>
#include <camera/NdkCaptureRequest.h>
#include <jni.h>
#include <stdio.h>

#define NATIVE(type, name) JNIEXPORT type JNICALL Java_org_andruna_camerandk_MainActivity_##name

static void on_camera(void* context, const char* id) {
    (void)id;
    ++*(int*)context;
}

static void on_device(void* context, ACameraDevice* device) {
    (void)context;
    (void)device;
}

static void on_error(void* context, ACameraDevice* device, int error) {
    (void)context;
    (void)device;
    (void)error;
}

NATIVE(jstring, cameras)(JNIEnv* env, jclass cls, jstring id) {
    (void)cls;
    char text[256];
    const char* camera = (*env)->GetStringUTFChars(env, id, NULL);
    ACameraManager* manager = ACameraManager_create();
    ACameraIdList* list = NULL;
    const camera_status_t listed = ACameraManager_getCameraIdList(manager, &list);
    const int count = list != NULL ? list->numCameras : -1;
    ACameraManager_deleteCameraIdList(list);

    int calls = 0;
    ACameraManager_AvailabilityCallbacks callbacks = {&calls, on_camera, on_camera};
    const camera_status_t added = ACameraManager_registerAvailabilityCallback(manager, &callbacks);
    const camera_status_t removed =
            ACameraManager_unregisterAvailabilityCallback(manager, &callbacks);

    ACameraMetadata* metadata = NULL;
    const camera_status_t known =
            ACameraManager_getCameraCharacteristics(manager, camera, &metadata);
    ACameraDevice* device = NULL;
    ACameraDevice_StateCallbacks states = {.onDisconnected = on_device, .onError = on_error};
    const camera_status_t opened = ACameraManager_openCamera(manager, camera, &states, &device);
    ACameraManager_delete(manager);
    (*env)->ReleaseStringUTFChars(env, id, camera);

    snprintf(text, sizeof text, "list %d of %d, callbacks %d %d %d, characteristics %d %d, open %d %d",
             listed, count, added, removed, calls, known, metadata != NULL, opened, device != NULL);
    return (*env)->NewStringUTF(env, text);
}

NATIVE(jstring, metadata)(JNIEnv* env, jclass cls, jobject characteristics) {
    (void)cls;
    char text[256];
    ACameraMetadata* m = ACameraMetadata_fromCameraMetadata(env, characteristics);
    if (m == NULL) return (*env)->NewStringUTF(env, "null");
    ACameraMetadata* copy = ACameraMetadata_copy(m);
    ACameraMetadata_free(m);

    ACameraMetadata_const_entry e = {0};
    const camera_status_t facing = ACameraMetadata_getConstEntry(copy, ACAMERA_LENS_FACING, &e);
    const int lens = facing == ACAMERA_OK && e.count == 1 ? e.data.u8[0] : -1;

    // Four numbers a stream: format, width, height, input or output.
    int jpeg = 0, blob = 0, input = 0;
    if (ACameraMetadata_getConstEntry(copy, ACAMERA_SCALER_AVAILABLE_STREAM_CONFIGURATIONS, &e) ==
        ACAMERA_OK) {
        for (uint32_t i = 0; i + 4 <= e.count; i += 4) {
            jpeg += e.data.i32[i] == 0x100;
            blob += e.data.i32[i] == 0x21;
            input += e.data.i32[i + 3] != 0;
        }
    }
    int32_t count = 0;
    const uint32_t* tags = NULL;
    ACameraMetadata_getAllTags(copy, &count, &tags);
    int listed = 0;
    for (int32_t i = 0; i < count; i++) listed += tags[i] == ACAMERA_LENS_FACING;
    // A tag of capture results is none of a camera's.
    const camera_status_t absent =
            ACameraMetadata_getConstEntry(copy, ACAMERA_SENSOR_TIMESTAMP, &e);
    ACameraMetadata_free(copy);

    snprintf(text, sizeof text, "facing %d, jpeg %d, blob %d, input %d, tags %d %d, absent %d", lens,
             jpeg > 0, blob, input, count > 10, listed, absent);
    return (*env)->NewStringUTF(env, text);
}

NATIVE(jboolean, isMetadata)(JNIEnv* env, jclass cls, jobject object) {
    (void)cls;
    ACameraMetadata* m = ACameraMetadata_fromCameraMetadata(env, object);
    const jboolean is = m != NULL;
    if (m != NULL) ACameraMetadata_free(m);
    return is;
}

NATIVE(jstring, outputs)(JNIEnv* env, jclass cls, jobject first, jobject second) {
    (void)cls;
    char text[256];
    ANativeWindow* a = ANativeWindow_fromSurface(env, first);
    ANativeWindow* b = ANativeWindow_fromSurface(env, second);
    ACaptureSessionOutputContainer* container = NULL;
    ACaptureSessionOutput* output = NULL;
    ACameraOutputTarget* target = NULL;
    const camera_status_t made[] = {
            ACaptureSessionOutputContainer_create(&container),
            ACaptureSessionOutput_create(a, &output),
            ACaptureSessionOutputContainer_add(container, output),
            ACaptureSessionOutputContainer_remove(container, output),
            ACameraOutputTarget_create(b, &target),
    };
    int failed = 0;
    for (size_t i = 0; i < sizeof made / sizeof *made; i++) failed += made[i] != ACAMERA_OK;
    // Without a camera there is no request to add a target to.
    const camera_status_t none = ACaptureRequest_addTarget(NULL, target);
    const camera_status_t window = ACaptureSessionOutput_create(NULL, &output);
    ACameraOutputTarget_free(target);
    ACaptureSessionOutput_free(output);
    ACaptureSessionOutputContainer_free(container);
    ANativeWindow_release(a);
    ANativeWindow_release(b);
    snprintf(text, sizeof text, "failed %d, no request %d, no window %d", failed, none, window);
    return (*env)->NewStringUTF(env, text);
}
