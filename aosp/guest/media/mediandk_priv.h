// Andruna: what the sources of libmediandk.so share (ADR 0198).
//
// AMediaFormat, the codec descriptions (AMediaCodecInfo, AMediaCodecStore)
// and what they use are AOSP's own sources; the codec, the extractor, the
// image reader and the rest are Andruna's (mediandk_*.cpp), on the host
// functions libmedia_jni.so uses too (ADR 0150).

#pragma once

#include <media/NdkMediaDataSource.h>
#include <media/NdkMediaError.h>
#include <media/NdkMediaFormat.h>
#include <media/NdkMediaFormatPriv.h>
#include <media/stagefright/foundation/AMessage.h>
#include <utils/StrongPointer.h>

#include <memory>

#include "../jni/media_common.h"

namespace andruna_mediandk {

// The host's format (andruna_codec.h) as a message and back. The crop
// rectangle is four integers on the host ("crop-left", ...) and one
// rectangle ("crop") in a message, as on Android.
android::sp<android::AMessage> toMessage(const andruna_media::Bytes& format);
andruna_media::Bytes fromMessage(const android::sp<android::AMessage>& message);

// A new AMediaFormat of a host format.
AMediaFormat* newFormat(const andruna_media::Bytes& format);

// The media_status_t of a host error (a negative errno).
media_status_t statusOf(int32_t error);

// Gives media_common.cpp the process's JavaVM (sources over HTTP need it);
// false when the process has none.
bool haveVm();

// The app's source as the extractor reads it; null when it cannot be read.
std::unique_ptr<andruna_media::Source> sourceOf(AMediaDataSource* source);

}  // namespace andruna_mediandk
