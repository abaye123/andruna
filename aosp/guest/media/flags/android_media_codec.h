// Andruna: the aconfig flags of android.media.codec that libmediandk's
// AOSP sources read (ADR 0198), all off as in the framework's Java code
// (aosp/framework/build.py). On Android this header is generated from
// frameworks/av's aconfig file.

#pragma once

namespace android::media::codec {

struct flag_provider {
    bool format_400_444_support() const { return false; }
    bool in_process_sw_codec_lfi() const { return false; }
    bool vvc_support() const { return false; }
};
inline constexpr flag_provider flags_off;
inline constexpr const flag_provider* provider_ = &flags_off;

inline bool format_400_444_support() { return flags_off.format_400_444_support(); }
inline bool vvc_support() { return flags_off.vvc_support(); }

}  // namespace android::media::codec
