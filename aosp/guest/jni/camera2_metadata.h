// CameraMetadataNative's buffers (camera2_metadata.cpp) for native code:
// libcamera2ndk.so (media/camera2ndk.cpp), exported by
// libandroid_runtime.so.

#pragma once

#include <jni.h>
#include <system/camera_metadata.h>

extern "C" {

// A copy of the metadata behind CameraMetadata.getNativeMetadataPtr(),
// for the caller to free (free_camera_metadata); null without memory.
__attribute__((visibility("default"))) camera_metadata_t* andruna_camera2_metadata_copy(jlong ptr);

// The tag of a key's name, such as "android.lens.facing".
__attribute__((visibility("default"))) bool andruna_camera2_tag_from_name(const char* name,
                                                                         uint32_t* tag);

}  // extern "C"
