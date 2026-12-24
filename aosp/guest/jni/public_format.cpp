// android.media.PublicFormatUtils: the public ImageFormat and PixelFormat
// values and the HAL format and dataspace pairs (AOSP has these in libui,
// which libandroid_runtime does not link here). Public values the HAL
// shares map one to one.

#include <jni.h>
#include <system/graphics.h>

#include "andruna_jni.h"

namespace {

constexpr int kJpegR = 0x1005;            // ImageFormat.JPEG_R
constexpr int kHeicUltraHdr = 0x1006;     // ImageFormat.HEIC_ULTRAHDR
constexpr int kRawDepth = 0x1002;         // RAW_DEPTH (hidden)
constexpr int kRawDepth10 = 0x1003;       // RAW_DEPTH10 (hidden)
constexpr int kDepthPointCloud = 0x101;   // ImageFormat.DEPTH_POINT_CLOUD
constexpr int kDepth16 = 0x44363159;      // ImageFormat.DEPTH16
constexpr int kDepthJpeg = 0x69656963;    // ImageFormat.DEPTH_JPEG
constexpr int kHeic = 0x48454946;         // ImageFormat.HEIC
constexpr int kJpeg = 0x100;              // ImageFormat.JPEG
constexpr int kY16 = 0x20363159;          // Y16 (hidden), HAL_PIXEL_FORMAT_Y16
constexpr int kDataspaceJpegR = 4101;     // Dataspace.JPEG_R
constexpr int kDataspaceHeifUltraHdr = 4102;  // Dataspace.HEIF_ULTRAHDR

jint halFormatOf(JNIEnv*, jclass, jint f) {
    switch (f) {
        case kJpeg:
        case kDepthPointCloud:
        case kDepthJpeg:
        case kHeic:
        case kHeicUltraHdr:
        case kJpegR:
            return HAL_PIXEL_FORMAT_BLOB;
        case kDepth16:
            return HAL_PIXEL_FORMAT_Y16;
        case 0x20:  // RAW_SENSOR
        case kRawDepth:
            return HAL_PIXEL_FORMAT_RAW16;
        case kRawDepth10:
            return HAL_PIXEL_FORMAT_RAW10;
        default:
            return f;
    }
}

jint halDataspaceOf(JNIEnv*, jclass, jint f) {
    switch (f) {
        case kJpeg:
        case 0x23:        // YUV_420_888
        case 0x11:        // NV21
        case 0x32315659:  // YV12
            return HAL_DATASPACE_V0_JFIF;
        case kDepthPointCloud:
        case kDepth16:
        case kRawDepth:
        case kRawDepth10:
            return HAL_DATASPACE_DEPTH;
        case 0x20:  // RAW_SENSOR
        case 0x24:  // RAW_PRIVATE
        case 0x25:  // RAW10
        case 0x26:  // RAW12
            return HAL_DATASPACE_ARBITRARY;
        case kDepthJpeg:
            return HAL_DATASPACE_DYNAMIC_DEPTH;
        case kHeic:
            return HAL_DATASPACE_HEIF;
        case kHeicUltraHdr:
            return kDataspaceHeifUltraHdr;
        case kJpegR:
            return kDataspaceJpegR;
        default:
            return HAL_DATASPACE_UNKNOWN;
    }
}

jint publicFormatOf(JNIEnv*, jclass, jint format, jint ds) {
    switch (format) {
        case HAL_PIXEL_FORMAT_RAW10:
            return ds == HAL_DATASPACE_DEPTH ? kRawDepth10 : 0x25;
        case HAL_PIXEL_FORMAT_RAW16:
            return ds == HAL_DATASPACE_DEPTH ? kRawDepth : 0x20;
        case HAL_PIXEL_FORMAT_Y16:
            return ds == HAL_DATASPACE_DEPTH ? kDepth16 : kY16;
        case HAL_PIXEL_FORMAT_BLOB:
            switch (ds) {
                case HAL_DATASPACE_DEPTH: return kDepthPointCloud;
                case HAL_DATASPACE_HEIF: return kHeic;
                case HAL_DATASPACE_DYNAMIC_DEPTH: return kDepthJpeg;
                case kDataspaceJpegR: return kJpegR;
                case kDataspaceHeifUltraHdr: return kHeicUltraHdr;
                default: return kJpeg;
            }
        case HAL_PIXEL_FORMAT_RGBA_8888:
        case HAL_PIXEL_FORMAT_RGBX_8888:
        case HAL_PIXEL_FORMAT_RGBA_FP16:
        case HAL_PIXEL_FORMAT_RGBA_1010102:
        case HAL_PIXEL_FORMAT_RGB_888:
        case HAL_PIXEL_FORMAT_RGB_565:
        case HAL_PIXEL_FORMAT_Y8:
        case HAL_PIXEL_FORMAT_RAW12:
        case 0x2C:  // RAW14
        case HAL_PIXEL_FORMAT_YCbCr_420_888:
        case HAL_PIXEL_FORMAT_YV12:
        case HAL_PIXEL_FORMAT_YCBCR_P010:
        case HAL_PIXEL_FORMAT_RAW_OPAQUE:
        case HAL_PIXEL_FORMAT_YCbCr_422_SP:
        case HAL_PIXEL_FORMAT_YCrCb_420_SP:
        case HAL_PIXEL_FORMAT_YCbCr_422_I:
        case HAL_PIXEL_FORMAT_IMPLEMENTATION_DEFINED:
            return format;
        default:
            return 0;  // UNKNOWN (also BGRA_8888, not public)
    }
}

const JNINativeMethod kFormats[] = {
    {"nativeGetHalFormat", "(I)I", reinterpret_cast<void*>(halFormatOf)},
    {"nativeGetHalDataspace", "(I)I", reinterpret_cast<void*>(halDataspaceOf)},
    {"nativeGetPublicFormat", "(II)I", reinterpret_cast<void*>(publicFormatOf)},
};

}  // namespace

int register_andruna_public_format(JNIEnv* env) {
    andrunaRegisterNatives(env, "android/media/PublicFormatUtils", kFormats,
                           sizeof(kFormats) / sizeof(kFormats[0]));
    return 0;
}
