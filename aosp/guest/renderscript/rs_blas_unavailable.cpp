// ScriptIntrinsicBLAS's intrinsic for libRSCpuRef (ADR 0222): AOSP's
// rsCpuIntrinsicBLAS.cpp needs external/cblas and gemmlowp, which Andruna
// does not build. The CPU reference makes no BLAS script, so the
// intrinsic is not created (patches/frameworks/rs 0003) and the app's
// first use of it fails with RenderScript's error for an object without
// an id.

#include <log/log.h>

#include "rsCpuCore.h"
#include "rsCpuScript.h"

#undef LOG_TAG
#define LOG_TAG "RenderScript"

namespace android {
namespace renderscript {

RsdCpuScriptImpl* rsdIntrinsic_BLAS(RsdCpuReferenceImpl* /*ctx*/, const Script* /*s*/,
                                    const Element* /*e*/) {
    ALOGE("ScriptIntrinsicBLAS is not available: this system has no BLAS library");
    return nullptr;
}

}  // namespace renderscript
}  // namespace android
